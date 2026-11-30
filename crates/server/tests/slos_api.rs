//! S9.3: recording an agreed SLO with who agreed it (R4, R7, R8). An SLO is created only from an
//! approved SLI and needs at least one named approver, in a role of SRE, development or business.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::{EdgeKind, NodeKind, NodeRecord};
use http_body_util::BodyExt;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use server::workspace::{FsWorkspace, Workspace};
use sre_core::redact::Redactor;
use sre_core::{
    Comparison, Condition, ConditionValue, Confidence, EventSource, EvidenceRef, FactEnvelope,
    GoodEvents, Id, Scalar, Sli, SliScope, Source, Stage, Status, Tenet, Threshold, Timestamp,
    ValidEvents,
};
use tower::ServiceExt;

const SLI: &str = "sli:web.buy.latency";
const SLO: &str = "slo:web.buy.latency";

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

fn sli(status: Status) -> Sli {
    let cond = |field: &str, op, v| Condition {
        field: field.into(),
        op,
        value: ConditionValue::One(v),
    };
    let mut s = Sli {
        id: Id::new(SLI).unwrap(),
        name: "Buy latency".into(),
        tenet: Tenet::Latency,
        scope: SliScope::Boundary,
        valid: ValidEvents {
            description: "buy requests".into(),
            source: EventSource::Span,
            service: "web".into(),
            name: "POST /buy".into(),
            filters: vec![],
        },
        good: GoodEvents {
            description: "answered in time".into(),
            conditions: vec![cond("duration_ms", Comparison::Lte, Scalar::Number(500.0))],
        },
        threshold: Some(Threshold {
            value: 500.0,
            unit: "ms".into(),
        }),
        envelope: FactEnvelope::new(
            Source::Llm,
            Confidence::new(0.6).unwrap(),
            EvidenceRef::new("evidence:x").unwrap(),
            Stage::Sli,
            Timestamp(1),
        ),
    };
    s.envelope.status = status;
    s
}

struct World {
    _dir: tempfile::TempDir,
    ws: Arc<FsWorkspace>,
    app: Router,
    project: String,
}

impl World {
    fn conn(&self) -> Connection {
        Connection::open(self.ws.db_path()).unwrap()
    }
    fn slos(&self) -> String {
        format!("/api/projects/{}/slos", self.project)
    }
    fn slo(&self, id: &str) -> String {
        format!("{}/{}", self.slos(), id.replace(':', "%3A"))
    }
    async fn create(&self, body: Value) -> (StatusCode, Value) {
        call(&self.app, "POST", &self.slos(), Some(body)).await
    }
    fn spans(&self, n: i64) {
        let conn = self.conn();
        for i in 0..n {
            let end = 1_700_000_000_000_000_000_i64 + i * 1_000_000;
            conn.execute(
                "INSERT INTO spans (trace_id, span_id, parent_span_id, service, name, kind, start_unix_nano, end_unix_nano, status_code, attributes_json) \
                 VALUES (?1, ?1, NULL, 'web', 'POST /buy', 'server', ?2, ?3, 'ok', '{}')",
                params![format!("t{i}"), end - 20_000_000, end],
            )
            .unwrap();
        }
    }
    fn simulation(&self) {
        self.conn()
            .execute(
                "INSERT INTO simulations (id, project_id, sli_id, config_json, status, origin, started_at, baseline_json) \
                 VALUES ('sim1', ?1, ?2, '{}', 'done', 'synthetic', 1, '{}')",
                params![self.project, SLI],
            )
            .unwrap();
    }
}

async fn world(sli_status: Status) -> World {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    let (_, p) = call(&app, "POST", "/api/projects", Some(json!({"name": "Demo"}))).await;
    let project = p["id"].as_str().unwrap().to_owned();
    ws.project_gate_for_journey(&project, 1).unwrap();
    let s = sli(sli_status);
    ws.project_graph(&project)
        .unwrap()
        .upsert_node(&NodeRecord::new(NodeKind::Sli, &s.id, &s).unwrap())
        .unwrap();
    World {
        _dir: dir,
        ws,
        app,
        project,
    }
}

fn body() -> Value {
    json!({"sli_id": SLI, "target": 0.995, "approvals": [
        {"name": "Alex Rivera", "role": "sre"},
        {"name": "Sam Okafor", "role": "business"}
    ]})
}

#[tokio::test]
async fn an_agreement_from_an_approved_sli_is_recorded_with_who_agreed_it() {
    let w = world(Status::Approved).await;
    w.simulation();
    let (s, v) = w.create(body()).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["slo"]["id"], SLO);
    assert_eq!(v["slo"]["name"], "Buy latency");
    assert_eq!(v["slo"]["target"], 0.995);
    assert_eq!(v["sli_id"], SLI);
    assert_eq!(v["window_days"], 30, "R7: always 30 days rolling");
    let approvals = v["approvals"].as_array().unwrap();
    assert_eq!(approvals.len(), 2);
    assert_eq!(
        (approvals[0]["name"].as_str(), approvals[0]["role"].as_str()),
        (Some("Alex Rivera"), Some("sre"))
    );
    assert_eq!(approvals[1]["role"], "business");
    assert!(approvals.iter().all(|a| a["at"].as_i64().unwrap() > 0));
    assert!(v["error_budget_policy"].is_null());
    assert!(v["created_at"].as_i64().unwrap() > 0);
    // The agreement is a fact that a person made: human, certain, and approved (R1, R4).
    let env = &v["slo"]["envelope"];
    assert_eq!(
        (
            env["source"].as_str(),
            env["status"].as_str(),
            env["confidence"].as_f64()
        ),
        (Some("human"), Some("approved"), Some(1.0))
    );
}

#[tokio::test]
async fn it_is_refused_without_a_named_approver_and_nothing_is_recorded() {
    let w = world(Status::Approved).await;
    let bad = [
        json!({"sli_id": SLI, "target": 0.995}),
        json!({"sli_id": SLI, "target": 0.995, "approvals": []}),
        json!({"sli_id": SLI, "target": 0.995, "approvals": [{"name": "", "role": "sre"}]}),
        json!({"sli_id": SLI, "target": 0.995, "approvals": [{"name": "   ", "role": "business"}]}),
    ];
    for b in bad {
        let (s, v) = w.create(b.clone()).await;
        assert_eq!(
            (s, v["code"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("approver_required")),
            "{b}: {v}"
        );
    }
    let (_, list) = call(&w.app, "GET", &w.slos(), None).await;
    assert_eq!(list["slos"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn it_is_refused_unless_the_sli_is_approved() {
    let proposed = world(Status::Proposed).await;
    let (s, v) = proposed.create(body()).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("sli_not_approved")),
        "{v}"
    );
    let verified = world(Status::Verified).await;
    let (s, v) = verified.create(body()).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("sli_not_approved")),
        "verified is not approved: {v}"
    );
    let w = world(Status::Approved).await;
    let (s, _) = w.create(json!({"sli_id": "sli:nope", "target": 0.99, "approvals": [{"name": "A", "role": "sre"}]})).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, list) = call(&proposed.app, "GET", &proposed.slos(), None).await;
    assert_eq!(list["slos"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn a_request_that_is_not_well_formed_is_a_400_and_the_window_cannot_be_chosen() {
    let w = world(Status::Approved).await;
    let ok = json!([{"name": "Alex", "role": "sre"}]);
    for bad in [
        json!({"sli_id": SLI, "target": 1.0, "approvals": ok}),
        json!({"sli_id": SLI, "target": 0.0, "approvals": ok}),
        json!({"sli_id": SLI, "target": "high", "approvals": ok}),
        json!({"sli_id": SLI, "target": 0.99, "approvals": [{"name": "Alex", "role": "janitor"}]}),
        json!({"sli_id": SLI, "target": 0.99, "approvals": [{"name": "Alex", "role": "sre", "extra": 1}]}),
        json!({"sli_id": SLI, "target": 0.99, "approvals": ok, "window_days": 7}),
        json!({"sli_id": SLI, "target": 0.99, "approvals": ok, "window": "7d"}),
        json!({"target": 0.99, "approvals": ok}),
        json!([]),
    ] {
        let (s, v) = w.create(bad.clone()).await;
        assert_eq!(
            (s, v["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("invalid_request")),
            "{bad}: {v}"
        );
    }
    let (_, list) = call(&w.app, "GET", &w.slos(), None).await;
    assert_eq!(list["slos"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn each_of_the_three_roles_is_accepted() {
    let w = world(Status::Approved).await;
    let (s, v) = w
        .create(json!({"sli_id": SLI, "target": 0.99, "approvals": [
            {"name": "A", "role": "sre"}, {"name": "B", "role": "development"}, {"name": "C", "role": "business"}]}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let roles: Vec<&str> = v["approvals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["sre", "development", "business"]);
}

#[tokio::test]
async fn an_sli_has_one_agreement_a_second_is_a_conflict() {
    let w = world(Status::Approved).await;
    assert_eq!(w.create(body()).await.0, StatusCode::CREATED);
    let (s, v) = w
        .create(json!({"sli_id": SLI, "target": 0.99, "approvals": [{"name": "Z", "role": "sre"}]}))
        .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("conflict")),
        "{v}"
    );
    let (_, list) = call(&w.app, "GET", &w.slos(), None).await;
    assert_eq!(list["slos"].as_array().unwrap().len(), 1);
    assert_eq!(
        list["slos"][0]["slo"]["target"], 0.995,
        "the first agreement stands"
    );
}

#[tokio::test]
async fn names_are_trimmed_redacted_capped_and_not_repeated() {
    let w = world(Status::Approved).await;
    let long = "N".repeat(300);
    let (s, v) = w
        .create(json!({"sli_id": SLI, "target": 0.99, "approvals": [
            {"name": "  Alex Rivera  ", "role": "sre"},
            {"name": "Alex Rivera", "role": "sre"},
            {"name": "Alex Rivera", "role": "development"},
            {"name": "key sk-proj-FAKEFAKEFAKEFAKE1234567890 Lee", "role": "business"},
            {"name": long, "role": "business"}]}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let a = v["approvals"].as_array().unwrap();
    assert_eq!(a[0]["name"], "Alex Rivera");
    // The same person in the same role twice is one approval; in another role it is another.
    assert_eq!(a.iter().filter(|x| x["name"] == "Alex Rivera").count(), 2);
    let all = serde_json::to_string(&v).unwrap();
    assert!(!all.contains("sk-proj-FAKEFAKE"), "{all}");
    assert!(
        a.iter()
            .all(|x| x["name"].as_str().unwrap().chars().count() <= 100)
    );
}

#[tokio::test]
async fn an_agreement_can_be_listed_and_read_back_by_id() {
    let w = world(Status::Approved).await;
    let (_, made) = w.create(body()).await;
    let (s, list) = call(&w.app, "GET", &w.slos(), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list["slos"][0], made);
    let (s, one) = call(&w.app, "GET", &w.slo(SLO), None).await;
    assert_eq!((s, &one), (StatusCode::OK, &made));
    let (s, v) = call(&w.app, "GET", &w.slo("slo:nope"), None).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    let (s, _) = call(&w.app, "GET", "/api/projects/ghost/slos", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_agreement_is_labelled_by_the_data_that_backs_it() {
    // R8: only a baseline: synthetic. Only imported spans: observed. Both: mixed. Neither: still
    // synthetic, since nothing real backs it.
    let cases: [(bool, bool, &str); 4] = [
        (true, false, "synthetic"),
        (false, true, "observed"),
        (true, true, "mixed"),
        (false, false, "synthetic"),
    ];
    for (sim, spans, want) in cases {
        let w = world(Status::Approved).await;
        if sim {
            w.simulation();
        }
        if spans {
            w.spans(20);
        }
        let (s, v) = w.create(body()).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        assert_eq!(v["origin"], want, "simulation {sim}, spans {spans}");
    }
}

#[tokio::test]
async fn the_agreement_is_a_graph_fact_linked_to_its_sli_and_is_audited() {
    let w = world(Status::Approved).await;
    w.create(body()).await;
    let graph = w.ws.project_graph(&w.project).unwrap();
    let node = graph.get_node(&Id::new(SLO).unwrap()).unwrap().unwrap();
    assert_eq!((node.kind, node.status), (NodeKind::Slo, Status::Approved));
    let out = graph
        .neighbours(
            &Id::new(SLO).unwrap(),
            graph::Direction::Outgoing,
            Some(EdgeKind::Targets),
        )
        .unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].node.id.as_str(), SLI);
    assert_eq!(out[0].edge.status, Status::Approved);
    let (actor, action, object): (String, String, String) = w
        .conn()
        .query_row(
            "SELECT actor, action, object FROM audit_log WHERE action = 'slo_agreed'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (actor.as_str(), action.as_str(), object.as_str()),
        ("Alex Rivera", "slo_agreed", SLO)
    );
}

#[tokio::test]
async fn one_projects_agreements_are_not_another_projects() {
    let w = world(Status::Approved).await;
    w.create(body()).await;
    let (_, p2) = call(
        &w.app,
        "POST",
        "/api/projects",
        Some(json!({"name": "Other"})),
    )
    .await;
    let other = p2["id"].as_str().unwrap();
    let (s, list) = call(&w.app, "GET", &format!("/api/projects/{other}/slos"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list["slos"].as_array().unwrap().len(), 0);
    let (s, _) = call(
        &w.app,
        "GET",
        &format!("/api/projects/{other}/slos/{}", SLO.replace(':', "%3A")),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_policy_endpoint_is_still_s9_4s_to_build() {
    let w = world(Status::Approved).await;
    w.create(body()).await;
    let (s, v) = call(
        &w.app,
        "PATCH",
        &w.slo(SLO),
        Some(json!({"actor": "A", "error_budget_policy": "x"})),
    )
    .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_IMPLEMENTED, Some("not_implemented")),
        "{v}"
    );
}

#[tokio::test]
async fn a_name_that_is_nothing_once_cleaned_is_not_a_named_approver() {
    let w = world(Status::Approved).await;
    let nameless = [
        "\u{200B}",                           // a zero-width space
        "\u{200B}\u{200D}\u{FEFF}",           // only invisible characters
        "\u{0007}\u{0000}",                   // control characters
        "sk-proj-FAKEFAKEFAKEFAKE1234567890", // a secret: redacted to nothing a person is called
        "  \u{200B} sk-proj-FAKEFAKEFAKEFAKE1234567890 ",
    ];
    for n in nameless {
        let (s, v) = w
            .create(
                json!({"sli_id": SLI, "target": 0.99, "approvals": [{"name": n, "role": "sre"}]}),
            )
            .await;
        assert_eq!(
            (s, v["code"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("approver_required")),
            "{n:?}: {v}"
        );
    }
    let (_, list) = call(&w.app, "GET", &w.slos(), None).await;
    assert_eq!(list["slos"].as_array().unwrap().len(), 0);
    // A real name next to a secret is fine: the secret goes, the person stays.
    let (s, v) = w
        .create(json!({"sli_id": SLI, "target": 0.99, "approvals": [{"name": "Lee sk-proj-FAKEFAKEFAKEFAKE1234567890", "role": "sre"}]}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert!(
        v["approvals"][0]["name"]
            .as_str()
            .unwrap()
            .starts_with("Lee")
    );
}

#[tokio::test]
async fn a_role_must_be_written_exactly_as_the_contract_says() {
    let w = world(Status::Approved).await;
    for role in ["SRE", "Sre", "Business", "dev", ""] {
        let (s, v) = w
            .create(json!({"sli_id": SLI, "target": 0.99, "approvals": [{"name": "Alex", "role": role}]}))
            .await;
        assert_eq!(
            (s, v["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("invalid_request")),
            "{role}: {v}"
        );
    }
}

#[tokio::test]
async fn a_rejected_sli_and_something_that_is_not_an_sli_cannot_be_agreed() {
    let rejected = world(Status::Rejected).await;
    let (s, v) = rejected.create(body()).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("sli_not_approved")),
        "{v}"
    );
    // An id that names another kind of fact, even an approved one, is not an SLI.
    let w = world(Status::Approved).await;
    let journey = sre_core::Journey {
        id: Id::new("journey:buy").unwrap(),
        name: "Buy".into(),
        kind: sre_core::JourneyKind::RequestResponse,
        description: "d".into(),
        business_impact: "b".into(),
        entry_point: "e".into(),
        envelope: {
            let mut e = FactEnvelope::new(
                Source::Human,
                Confidence::new(1.0).unwrap(),
                EvidenceRef::new("form").unwrap(),
                Stage::Journey,
                Timestamp(1),
            );
            e.status = Status::Approved;
            e
        },
    };
    w.ws.project_graph(&w.project)
        .unwrap()
        .upsert_node(&NodeRecord::new(NodeKind::Journey, &journey.id, &journey).unwrap())
        .unwrap();
    let (s, v) = w
        .create(json!({"sli_id": "journey:buy", "target": 0.99, "approvals": [{"name": "A", "role": "sre"}]}))
        .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found")),
        "{v}"
    );
}
