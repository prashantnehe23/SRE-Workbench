//! S6.3 (server side): the FMEA rows with their RPN, a person's edit of the scores, and the stage.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::{EdgeKind, EdgeRecord, FactKey, NodeKind, NodeRecord, StoredFact};
use http_body_util::BodyExt;
use ingest::manifest::declared;
use llm::config::ProviderId;
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use pipeline::reconcile::run_topology_stage;
use rusqlite::Connection;
use serde_json::{Value, json};
use server::models::FixedModels;
use server::workspace::{FsWorkspace, Workspace};
use sre_core::redact::Redactor;
use sre_core::{
    CallMode, Calls, Component, ComponentKind, Confidence, Evidence, EvidenceLocator, EvidenceRef,
    FactEnvelope, Id, Source, Stage, Status, Timestamp,
};
use telemetry::import::import_bytes;
use telemetry::topology::derive;
use tower::ServiceExt;

const NOW: i64 = 1_764_345_600_000;

/// Answers every component with an error mode and a timeout mode, citing the first evidence offered.
struct Model;
impl Provider for Model {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, r: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let user = r.user.as_str();
        let value = |p: &str| {
            user.lines()
                .find_map(|l| l.strip_prefix(p))
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        let cid = value("component: ");
        let ev = user
            .split("evidence ids you may cite:\n- ")
            .nth(1)
            .and_then(|x| x.lines().next())
            .unwrap_or("")
            .to_owned();
        let fm = |cat: &str, s: u8, o: u8, d: u8| {
            json!({"component": cid, "catalogue_id": cat, "name": cat, "cause": "c", "effect": "e",
                   "tenet": "availability", "severity": s, "occurrence": o, "detection": d,
                   "rationale": "because", "evidence": [ev]})
        };
        let modes = if user.contains("kind: synchronous_call") {
            vec![
                fm("sync_call.error", 9, 4, 2),
                fm("sync_call.timeout", 9, 3, 6),
            ]
        } else {
            vec![fm("compute.crash", 8, 3, 3)]
        };
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&json!({"failure_modes": modes}).to_string()),
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
            },
        })
    }
}

struct Fx {
    _dir: tempfile::TempDir,
    app: Router,
    project: String,
}

fn trace(n: u8) -> String {
    format!("{n:032x}")
}
fn sid(n: u32) -> String {
    format!("{n:016x}")
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn envelope(source: Source, evidence: &str, stage: Stage) -> FactEnvelope {
    FactEnvelope::new(
        source,
        Confidence::new(0.9).unwrap(),
        EvidenceRef::new(evidence).unwrap(),
        stage,
        Timestamp(NOW),
    )
    .with_commit("abc123")
}

/// A project: journey `web POST /buy` described, spans web -> api in 3 traces, topology verified,
/// one call component and one handler for web, earlier stages approved.
async fn fx(with_model: bool) -> Fx {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    if with_model {
        ws.set_models(Arc::new(FixedModels {
            provider: Arc::new(Model),
            model: "m".into(),
        }))
        .unwrap();
    }
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    // Describing the journey needs a model of its own.
    ws.set_models(Arc::new(FixedModels {
        provider: Arc::new(Journey),
        model: "m".into(),
    }))
    .unwrap();
    let (_, p) = call(&app, "POST", "/api/projects", Some(json!({"name": "Demo"}))).await;
    let project = p["id"].as_str().unwrap().to_owned();
    let (s, _) = call(
        &app,
        "PUT",
        &format!("/api/projects/{project}/journey"),
        Some(
            json!({"name": "Buy", "kind": "request_response", "description": "d",
                    "business_impact": "b", "entry_point": "web POST /buy"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    if with_model {
        ws.set_models(Arc::new(FixedModels {
            provider: Arc::new(Model),
            model: "m".into(),
        }))
        .unwrap();
    }
    let mut sql = Connection::open(ws.db_path()).unwrap();
    let span = |t: u8, id: u32, parent: Option<u32>, name: &str, kind: u8| -> Value {
        json!({"traceId": trace(t), "spanId": sid(id), "parentSpanId": parent.map(sid).unwrap_or_default(),
               "name": name, "kind": kind, "startTimeUnixNano": "1", "endTimeUnixNano": "2"})
    };
    let (mut web, mut api) = (vec![], vec![]);
    for t in 1..=3u8 {
        let b = u32::from(t) * 100;
        web.push(span(t, b, None, "POST /buy", 2));
        web.push(span(t, b + 1, Some(b), "to api", 3));
        api.push(span(t, b + 2, Some(b + 1), "h", 2));
    }
    let rs = |n: &str, s: Vec<Value>| json!({"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": n}}]}, "scopeSpans": [{"spans": s}]});
    import_bytes(
        &mut sql,
        json!({"resourceSpans": [rs("web", web), rs("api", api)]})
            .to_string()
            .as_bytes(),
        "t.json",
    )
    .unwrap();
    let (gate, run) = ws.project_gate(&project).unwrap();
    let engine = gate.engine();
    let d = derive(&sql, Timestamp(NOW)).unwrap();
    run_topology_stage(
        engine,
        &run,
        &project,
        &declared(&[], &[], Timestamp(NOW)),
        &d,
        NOW,
    )
    .unwrap();
    for f in engine.graph().list_by_status(Status::Proposed).unwrap() {
        let (key, keep) = match f {
            StoredFact::Node(n) => {
                let keep = n.id.as_str().starts_with("service:")
                    || n.id.as_str().starts_with("evidence:trace");
                (FactKey::Node(n.id), keep)
            }
            StoredFact::Edge(e) => (FactKey::Edge(e.key()), true),
        };
        if keep {
            engine.graph().set_status(&key, Status::Verified).unwrap();
        }
    }
    // The code stage's facts, as far as the FMEA needs them.
    let g = engine.graph();
    let comp = |name: &str, kind| -> (Id, Id) {
        let ev = Id::new(format!("evidence:code:{name}")).unwrap();
        let e = Evidence {
            id: ev.clone(),
            locator: EvidenceLocator::Code {
                file: "src/web.go".into(),
                line_start: 1,
                line_end: 3,
                symbol: Some("Handle".into()),
            },
            envelope: envelope(Source::Code, ev.as_str(), Stage::Code),
        };
        g.upsert_node(&NodeRecord::new(NodeKind::Evidence, &ev, &e).unwrap())
            .unwrap();
        g.set_status(&FactKey::Node(ev.clone()), Status::Verified)
            .unwrap();
        let cid = Id::new(format!("component:web.{name}")).unwrap();
        let c = Component {
            id: cid.clone(),
            service_id: Id::new("service:web").unwrap(),
            name: name.into(),
            kind,
            envelope: envelope(Source::Code, ev.as_str(), Stage::Code),
        };
        g.upsert_node(&NodeRecord::new(NodeKind::Component, &cid, &c).unwrap())
            .unwrap();
        g.set_status(&FactKey::Node(cid.clone()), Status::Verified)
            .unwrap();
        (cid, ev)
    };
    let (call_c, ev) = comp("call.api.Handle", ComponentKind::SynchronousCall);
    comp("handler.Buy", ComponentKind::Compute);
    let to = Id::new("service:api").unwrap();
    let calls = Calls {
        from: call_c.clone(),
        to: to.clone(),
        protocol: "grpc".into(),
        mode: CallMode::Sync,
        call_count: None,
        timeout_ms: None,
        retries: None,
        envelope: envelope(Source::Code, ev.as_str(), Stage::Code),
    };
    let e = EdgeRecord::new(EdgeKind::Calls, &call_c, &to, &calls).unwrap();
    g.upsert_edge(&e).unwrap();
    g.set_status(&FactKey::Edge(e.key()), Status::Verified)
        .unwrap();
    // The journey is approved and so are the stages before the FMEA.
    g.set_status(
        &FactKey::Node(Id::new(format!("journey:{project}")).unwrap()),
        Status::Approved,
    )
    .unwrap();
    sql.execute(
        "UPDATE stage_runs SET status = 'approved' WHERE run_id = ?1 AND stage IN ('journey','topology','code','service_view')",
        [&run],
    )
    .unwrap();
    Fx {
        _dir: dir,
        app,
        project,
    }
}

struct Journey;
impl Provider for Journey {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let a = json!({"journey": {"name": "x", "kind": "request_response", "description": "x", "business_impact": "x", "entry_point": "x"},
                       "steps": [{"position": 1, "name": "Buy", "description": "buys"}]});
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&a.to_string()),
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
            },
        })
    }
}

fn uri(f: &Fx, rest: &str) -> String {
    format!("/api/projects/{}/{rest}", f.project)
}

#[tokio::test]
async fn running_the_stage_needs_the_service_view_approved_and_a_model() {
    // A project with no model configured at all.
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    let (_, p) = call(&app, "POST", "/api/projects", Some(json!({"name": "E"}))).await;
    let id = p["id"].as_str().unwrap().to_owned();
    let url = format!("/api/projects/{id}/stages/fmea/start");
    // The gate is first: nothing is approved yet.
    let (s, e) = call(&app, "POST", &url, None).await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::CONFLICT, Some("stage_blocked")),
        "{e}"
    );
    assert!(e["message"].as_str().unwrap().contains("service_view"));
    // Approved: now the missing model is what stops it, and the message says what to set.
    Connection::open(ws.db_path())
        .unwrap()
        .execute(
            "UPDATE stage_runs SET status = 'approved' WHERE stage = 'service_view'",
            [],
        )
        .unwrap();
    let (s, e) = call(&app, "POST", &url, None).await;
    assert_eq!(
        (s, e["code"].as_str()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("model_not_configured")
        )
    );
    assert!(e["message"].as_str().unwrap().contains("OPENAI_API_KEY"));
}

#[tokio::test]
async fn the_rows_come_back_with_their_rpn_highest_first_and_what_they_rest_on() {
    let f = fx(true).await;
    let (s, st) = call(&f.app, "POST", &uri(&f, "stages/fmea/start"), None).await;
    assert_eq!(
        (s, st["status"].as_str()),
        (StatusCode::ACCEPTED, Some("awaiting_approval")),
        "{st}"
    );
    let (s, v) = call(&f.app, "GET", &uri(&f, "fmea"), None).await;
    assert_eq!(s, StatusCode::OK);
    let rows = v["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "two modes for the call, one for the handler");
    let rpns: Vec<i64> = rows.iter().map(|r| r["rpn"].as_i64().unwrap()).collect();
    assert!(rpns.windows(2).all(|w| w[0] >= w[1]), "{rpns:?}");
    for r in rows {
        let p = r["severity"].as_i64().unwrap()
            * r["occurrence"].as_i64().unwrap()
            * r["detection"].as_i64().unwrap();
        assert_eq!(r["rpn"].as_i64().unwrap(), p, "the server computes the RPN");
        assert!(r["rationale"].as_str().unwrap().contains("because"));
        assert!(!r["evidence"].as_array().unwrap().is_empty());
        assert_eq!(r["failure_mode"]["body"]["envelope"]["source"], "llm");
        // No repository is registered, so nothing the model cited could be checked: it says so.
        assert_eq!(r["failure_mode"]["body"]["envelope"]["status"], "proposed");
    }
    // The rules lifted what the model left low: occurrence for the timeout mode (no timeout configured).
    let t = rows
        .iter()
        .find(|r| r["failure_mode"]["body"]["catalogue_id"] == "sync_call.timeout")
        .unwrap();
    assert_eq!(
        (
            t["occurrence"].as_i64(),
            t["score_sources"]["occurrence"].as_str()
        ),
        (Some(6), Some("rule"))
    );
}

#[tokio::test]
async fn an_edit_makes_the_scores_human_reorders_the_rows_and_stops_after_approval() {
    let f = fx(true).await;
    call(&f.app, "POST", &uri(&f, "stages/fmea/start"), None).await;
    let (_, v) = call(&f.app, "GET", &uri(&f, "fmea"), None).await;
    let last = v["rows"].as_array().unwrap().last().unwrap().clone();
    let id = last["failure_mode"]["id"].as_str().unwrap().to_owned();
    let url = uri(&f, &format!("fmea/{id}"));
    let (s, row) = call(
        &f.app,
        "PATCH",
        &url,
        Some(json!({"actor": "Alex Rivera", "severity": 10, "occurrence": 10, "detection": 10})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{row}");
    assert_eq!(row["rpn"], 1000);
    assert_eq!(row["score_sources"]["severity"], "human");
    assert_eq!(row["failure_mode"]["body"]["envelope"]["source"], "human");
    let (_, v) = call(&f.app, "GET", &uri(&f, "fmea"), None).await;
    assert_eq!(
        v["rows"][0]["failure_mode"]["id"],
        id.as_str(),
        "it is now the highest"
    );
    // Bad input.
    for bad in [
        json!({"actor": "A", "severity": 0}),
        json!({"actor": "A", "occurrence": 11}),
        json!({"actor": "A"}),
        json!({"actor": " ", "severity": 5}),
        json!({"severity": 5}),
    ] {
        assert_eq!(
            call(&f.app, "PATCH", &url, Some(bad)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            &uri(&f, "fmea/failure_mode:nope"),
            Some(json!({"actor": "A", "severity": 5}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    // Approve the stage: edits stop.
    let (s, _) = call(
        &f.app,
        "POST",
        &uri(&f, "stages/fmea/approve"),
        Some(json!({"approver_name": "Sam", "approver_role": "sre"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            &url,
            Some(json!({"actor": "A", "severity": 5}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (_, v) = call(&f.app, "GET", &uri(&f, "fmea"), None).await;
    assert_eq!(
        v["rows"][0]["failure_mode"]["body"]["envelope"]["status"],
        "approved"
    );
}

#[tokio::test]
async fn rows_carry_their_priority_band_and_the_watchlist_flag_and_a_downgrade_needs_a_reason() {
    let f = fx(true).await;
    call(&f.app, "POST", &uri(&f, "stages/fmea/start"), None).await;
    let (_, v) = call(&f.app, "GET", &uri(&f, "fmea"), None).await;
    for r in v["rows"].as_array().unwrap() {
        assert!(["medium", "high", "critical"].contains(&r["priority"]["band"].as_str().unwrap()));
        assert!(r["priority"]["reason"].as_str().unwrap().contains("RPN"));
        assert_eq!(r["watchlist"], r["severity"].as_i64().unwrap() >= 9);
    }
    // The model scored the call's modes severity 9: they are on the watchlist, whatever their RPN.
    let row = v["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["watchlist"] == true)
        .unwrap()
        .clone();
    let id = row["failure_mode"]["id"].as_str().unwrap().to_owned();
    let url = uri(&f, &format!("fmea/{id}"));
    let (s, e) = call(
        &f.app,
        "PATCH",
        &url,
        Some(json!({"actor": "A", "severity": 5})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert!(e.to_string().contains("reason"), "{e}");
    let (s, out) = call(
        &f.app,
        "PATCH",
        &url,
        Some(json!({"actor": "A", "severity": 5, "justification": "The failure is absorbed by a retry in the client"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(out["watchlist"], false);
    assert!(
        out["rationale"]
            .as_str()
            .unwrap()
            .contains("absorbed by a retry")
    );
}
