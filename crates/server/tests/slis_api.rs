//! S7.4 (server side): the SLI stage over HTTP, the cards' data, edit and drop, and the gate.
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
    FactEnvelope, FailureMode, Id, Score, ScoreSource, ScoreSources, Source, Stage, Status, Tenet,
    Timestamp,
};
use telemetry::import::import_bytes;
use telemetry::topology::derive;
use tower::ServiceExt;

const NOW: i64 = 1_764_345_600_000;
const CALL: &str = "component:web.call.api.Handle";
const HANDLER: &str = "component:web.handler.Buy";
const API_HANDLER: &str = "component:api.handler.Serve";
const FM_TIMEOUT: &str = "failure_mode:web.call.api.Handle.sync_call.timeout";
const FM_CRASH: &str = "failure_mode:web.handler.Buy.compute.crash";

fn sli(name: &str, tenet: &str, scope: &str, at: &str, fms: &[&str]) -> Value {
    let latency = tenet == "latency";
    json!({
        "name": name, "tenet": tenet, "scope": scope, "measured_at": at,
        "valid": {"description": "requests", "source": "span", "service": "web", "name": "POST /buy", "filters": []},
        "good": {"description": "good ones", "conditions": if latency {
            json!([{"field": "duration_ms", "op": "lte", "value": 300}])
        } else {
            json!([{"field": "status_code", "op": "neq", "value": "ERROR"}])
        }},
        "threshold": if latency { json!({"value": 300, "unit": "ms"}) } else { Value::Null },
        "failure_modes": fms, "instrumentation_needed": null, "rationale": "because"
    })
}

struct Answers(Value);
impl Provider for Answers {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&self.0.to_string()),
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
            },
        })
    }
}

struct Fx {
    _dir: tempfile::TempDir,
    ws: Arc<FsWorkspace>,
    app: Router,
    project: String,
}

fn env(source: Source, evidence: &str, stage: Stage) -> FactEnvelope {
    FactEnvelope::new(
        source,
        Confidence::new(0.9).unwrap(),
        EvidenceRef::new(evidence).unwrap(),
        stage,
        Timestamp(NOW),
    )
    .with_commit("abc123")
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

struct JourneyModel;
impl Provider for JourneyModel {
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

/// A project ready for the SLI stage: journey described and approved, spans, topology verified,
/// components, urgent approved failure modes, and every earlier stage approved.
async fn fx(answer: Value) -> Fx {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    ws.set_models(Arc::new(FixedModels {
        provider: Arc::new(JourneyModel),
        model: "m".into(),
    }))
    .unwrap();
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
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
    ws.set_models(Arc::new(FixedModels {
        provider: Arc::new(Answers(answer)),
        model: "m".into(),
    }))
    .unwrap();
    let mut sql = Connection::open(ws.db_path()).unwrap();
    let span = |t: u8, id: u32, parent: Option<u32>, name: &str, kind: u8| -> Value {
        json!({"traceId": format!("{t:032x}"), "spanId": format!("{id:016x}"),
               "parentSpanId": parent.map(|p| format!("{p:016x}")).unwrap_or_default(),
               "name": name, "kind": kind, "startTimeUnixNano": "1", "endTimeUnixNano": "2"})
    };
    let (mut web, mut api) = (vec![], vec![]);
    for t in 1..=3u8 {
        let b = u32::from(t) * 100;
        web.push(span(t, b, None, "POST /buy", 2));
        web.push(span(t, b + 1, Some(b), "GET api", 3));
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
    let g = engine.graph();
    for f in g.list_by_status(Status::Proposed).unwrap() {
        let (key, keep) = match f {
            StoredFact::Node(n) => {
                let keep = n.id.as_str().starts_with("service:")
                    || n.id.as_str().starts_with("evidence:trace");
                (FactKey::Node(n.id), keep)
            }
            StoredFact::Edge(e) => (FactKey::Edge(e.key()), true),
        };
        if keep {
            g.set_status(&key, Status::Verified).unwrap();
        }
    }
    let put = |n: NodeRecord, st: Status| {
        g.upsert_node(&n).unwrap();
        g.set_status(&FactKey::Node(n.id.clone()), st).unwrap();
    };
    let evidence = |name: &str| -> Id {
        let ev = Id::new(format!("evidence:code:{name}")).unwrap();
        let e = Evidence {
            id: ev.clone(),
            locator: EvidenceLocator::Code {
                file: "src/web.go".into(),
                line_start: 1,
                line_end: 3,
                symbol: Some("Handle".into()),
            },
            envelope: env(Source::Code, ev.as_str(), Stage::Code),
        };
        put(
            NodeRecord::new(NodeKind::Evidence, &ev, &e).unwrap(),
            Status::Verified,
        );
        ev
    };
    for (cid, kind) in [
        (CALL, ComponentKind::SynchronousCall),
        (HANDLER, ComponentKind::Compute),
        (API_HANDLER, ComponentKind::Compute),
    ] {
        let ev = evidence(cid);
        let c = Component {
            id: Id::new(cid).unwrap(),
            service_id: Id::new(if cid == API_HANDLER {
                "service:api"
            } else {
                "service:web"
            })
            .unwrap(),
            name: cid.rsplit('.').next().unwrap().into(),
            kind,
            envelope: env(Source::Code, ev.as_str(), Stage::Code),
        };
        put(
            NodeRecord::new(NodeKind::Component, &c.id, &c).unwrap(),
            Status::Verified,
        );
    }
    let to = Id::new("service:api").unwrap();
    let call_id = Id::new(CALL).unwrap();
    let ev = evidence("call");
    let calls = Calls {
        from: call_id.clone(),
        to: to.clone(),
        protocol: "grpc".into(),
        mode: CallMode::Sync,
        call_count: None,
        timeout_ms: None,
        retries: None,
        envelope: env(Source::Code, ev.as_str(), Stage::Code),
    };
    let e = EdgeRecord::new(EdgeKind::Calls, &call_id, &to, &calls).unwrap();
    g.upsert_edge(&e).unwrap();
    g.set_status(&FactKey::Edge(e.key()), Status::Verified)
        .unwrap();
    for (fid, comp, cat, sod) in [
        (FM_TIMEOUT, CALL, "sync_call.timeout", (9, 6, 5)),
        (FM_CRASH, HANDLER, "compute.crash", (10, 3, 3)),
    ] {
        let ev = evidence(fid);
        let s = |n| Score::new(n).unwrap();
        let fm = FailureMode {
            id: Id::new(fid).unwrap(),
            component_id: Id::new(comp).unwrap(),
            catalogue_id: Some(cat.into()),
            name: cat.into(),
            effect: "e".into(),
            cause: "c".into(),
            tenet: Tenet::Availability,
            severity: s(sod.0),
            occurrence: s(sod.1),
            detection: s(sod.2),
            score_sources: ScoreSources {
                severity: ScoreSource::Model,
                occurrence: ScoreSource::Model,
                detection: ScoreSource::Model,
            },
            path_seen: true,
            rationale: None,
            envelope: env(Source::Llm, ev.as_str(), Stage::Fmea),
        };
        put(
            NodeRecord::new(NodeKind::FailureMode, &fm.id, &fm).unwrap(),
            Status::Approved,
        );
    }
    g.set_status(
        &FactKey::Node(Id::new(format!("journey:{project}")).unwrap()),
        Status::Approved,
    )
    .unwrap();
    sql.execute(
        "UPDATE stage_runs SET status = 'approved' WHERE run_id = ?1 AND stage IN ('journey','topology','code','service_view','fmea')",
        [&run],
    )
    .unwrap();
    Fx {
        _dir: dir,
        ws,
        app,
        project,
    }
}

fn good_answer() -> Value {
    json!({"slis": [
        sli("Buy availability", "availability", "boundary", HANDLER, &[FM_CRASH]),
        sli("Buy latency", "latency", "boundary", HANDLER, &[FM_CRASH]),
        sli("API call availability", "availability", "component", CALL, &[FM_TIMEOUT]),
    ]})
}

fn uri(f: &Fx, rest: &str) -> String {
    format!("/api/projects/{}/{rest}", f.project)
}

const LAT: &str = "sli:boundary.web.handler.Buy.latency";
const AVAIL: &str = "sli:boundary.web.handler.Buy.availability";
const COMP: &str = "sli:component.web.call.api.Handle.availability";

#[tokio::test]
async fn running_the_stage_then_listing_gives_cards_with_position_failure_modes_and_instrumentation()
 {
    let f = fx(good_answer()).await;
    let (s, st) = call(&f.app, "POST", &uri(&f, "stages/sli/start"), None).await;
    assert_eq!(
        (s, st["status"].as_str()),
        (StatusCode::ACCEPTED, Some("awaiting_approval")),
        "{st}"
    );
    let (s, v) = call(&f.app, "GET", &uri(&f, "slis"), None).await;
    assert_eq!(s, StatusCode::OK);
    let slis = v["slis"].as_array().unwrap();
    assert_eq!(slis.len(), 3);
    // Boundary first.
    let scopes: Vec<&str> = slis
        .iter()
        .map(|c| c["sli"]["scope"].as_str().unwrap())
        .collect();
    assert_eq!(scopes, ["boundary", "boundary", "component"]);
    let comp = slis.iter().find(|c| c["sli"]["id"] == COMP).unwrap();
    assert_eq!(comp["measured_at"], CALL);
    assert_eq!(
        comp["position"],
        json!({"service": "web", "component": "Handle", "calls": ["api"], "called_by": []})
    );
    assert_eq!(comp["failure_modes"], json!([FM_TIMEOUT]));
    // The plan is worked out from the spans: `POST /buy` of web is in the store.
    assert_eq!(comp["instrumentation"]["existing"], true);
    assert_eq!(
        comp["instrumentation"]["existing_spans"],
        json!(["POST /buy"])
    );
    // No repository is registered, so what they cite is unchecked: proposed, and the card shows it.
    assert_eq!(comp["sli"]["envelope"]["status"], "proposed");
    let _ = &f.ws;
}

#[tokio::test]
async fn an_edit_makes_the_sli_the_persons_own_and_a_bad_one_is_a_400() {
    let f = fx(good_answer()).await;
    call(&f.app, "POST", &uri(&f, "stages/sli/start"), None).await;
    let url = uri(&f, &format!("slis/{LAT}"));
    let (s, v) = call(
        &f.app,
        "PATCH",
        &url,
        Some(json!({"actor": "Alex Rivera", "name": "Buy is quick", "threshold": {"value": 800, "unit": "ms"}})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["sli"]["name"], "Buy is quick");
    assert_eq!(v["sli"]["threshold"]["value"], 800.0);
    assert_eq!(
        v["sli"]["good"]["conditions"][0]["value"], 800.0,
        "the condition follows the threshold"
    );
    assert_eq!(v["sli"]["envelope"]["source"], "human");
    for bad in [
        json!({"actor": "A", "threshold": null}),
        json!({"actor": "A", "good": {"description": "g", "conditions": [{"field": "p95", "op": "lte", "value": 3}]}}),
        json!({"actor": " ", "name": "x"}),
        json!({"actor": "A"}),
        json!({"actor": "A", "color": "red"}),
        json!({"name": "x"}),
    ] {
        let (s, e) = call(&f.app, "PATCH", &url, Some(bad.clone())).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad} -> {e}");
    }
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            &uri(&f, "slis/sli:nope"),
            Some(json!({"actor": "A", "name": "x"}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_dropped_sli_leaves_the_list_and_only_what_is_kept_is_approved() {
    let f = fx(good_answer()).await;
    call(&f.app, "POST", &uri(&f, "stages/sli/start"), None).await;
    let (s, dropped) = call(
        &f.app,
        "PATCH",
        &uri(&f, &format!("slis/{COMP}")),
        Some(json!({"actor": "Alex", "dropped": true, "reason": "The team will not use it"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{dropped}");
    assert_eq!(dropped["sli"]["envelope"]["status"], "rejected");
    let (_, v) = call(&f.app, "GET", &uri(&f, "slis"), None).await;
    assert_eq!(v["slis"].as_array().unwrap().len(), 2);
    // A drop takes no other change, and the last boundary SLI stays.
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            &uri(&f, &format!("slis/{LAT}")),
            Some(json!({"actor": "A", "dropped": true, "reason": "The team will not use it", "name": "x"}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            &uri(&f, &format!("slis/{LAT}")),
            Some(json!({"actor": "A", "dropped": true, "reason": "The team will not use it"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (s, e) = call(
        &f.app,
        "PATCH",
        &uri(&f, &format!("slis/{AVAIL}")),
        Some(json!({"actor": "A", "dropped": true, "reason": "The team will not use it"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    // A drop needs a reason, and a reason only goes with a drop.
    for bad in [
        json!({"actor": "A", "dropped": true}),
        json!({"actor": "A", "dropped": true, "reason": "short"}),
        json!({"actor": "A", "name": "x", "reason": "This is not a drop at all"}),
    ] {
        assert_eq!(
            call(
                &f.app,
                "PATCH",
                &uri(&f, &format!("slis/{AVAIL}")),
                Some(bad.clone())
            )
            .await
            .0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    // Approve: only the kept SLI becomes approved; the dropped ones stay rejected.
    let (s, _) = call(
        &f.app,
        "POST",
        &uri(&f, "stages/sli/approve"),
        Some(json!({"approver_name": "Sam", "approver_role": "sre", "comment": "Only the boundary one"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = call(&f.app, "GET", &uri(&f, "slis"), None).await;
    let live = v["slis"].as_array().unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0]["sli"]["envelope"]["status"], "approved");
    // After approval nothing changes.
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            &uri(&f, &format!("slis/{AVAIL}")),
            Some(json!({"actor": "A", "name": "again"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn the_stage_needs_the_fmea_approved_and_a_model_that_answers_well() {
    // The FMEA is not approved: 409 stage_blocked.
    let f = fx(good_answer()).await;
    Connection::open(f.ws.db_path())
        .unwrap()
        .execute(
            "UPDATE stage_runs SET status = 'awaiting_approval' WHERE stage = 'fmea'",
            [],
        )
        .unwrap();
    let (s, e) = call(&f.app, "POST", &uri(&f, "stages/sli/start"), None).await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::CONFLICT, Some("stage_blocked")),
        "{e}"
    );
    // No boundary SLI in the answer: 502 and the stage fails.
    let f = fx(
        json!({"slis": [sli("Only component", "availability", "component", CALL, &[FM_TIMEOUT])]}),
    )
    .await;
    let (s, e) = call(&f.app, "POST", &uri(&f, "stages/sli/start"), None).await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::BAD_GATEWAY, Some("model_output_invalid")),
        "{e}"
    );
}

#[tokio::test]
async fn an_edit_cannot_move_the_last_boundary_sli_to_component_scope() {
    let f = fx(good_answer()).await;
    call(&f.app, "POST", &uri(&f, "stages/sli/start"), None).await;
    let body = json!({"actor": "A", "scope": "component"});
    // Two boundary SLIs and one component SLI: moving one leaves two component SLIs, and one boundary.
    let (s, v) = call(
        &f.app,
        "PATCH",
        &uri(&f, &format!("slis/{LAT}")),
        Some(body.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, e) = call(
        &f.app,
        "PATCH",
        &uri(&f, &format!("slis/{AVAIL}")),
        Some(body),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert!(e.to_string().contains("boundary"), "{e}");
}

#[tokio::test]
async fn a_card_says_who_calls_the_service_it_sits_in_so_it_can_be_drawn_in_place() {
    let f = fx(json!({"slis": [
        sli("Buy availability", "availability", "boundary", HANDLER, &[FM_CRASH]),
        sli("API availability", "availability", "component", API_HANDLER, &[FM_TIMEOUT]),
    ]}))
    .await;
    let (st, started) = call(&f.app, "POST", &uri(&f, "stages/sli/start"), None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{started}");
    let (_, v) = call(&f.app, "GET", &uri(&f, "slis"), None).await;
    let ids: Vec<&str> = v["slis"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["sli"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    let card = v["slis"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["measured_at"] == API_HANDLER)
        .unwrap();
    assert_eq!(
        card["position"],
        json!({"service": "api", "component": "Serve", "calls": [], "called_by": ["web"]})
    );
}
