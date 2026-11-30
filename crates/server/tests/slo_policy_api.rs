//! S9.4: the error budget policy of an agreed SLO: a draft written from its own numbers, an edit
//! that is audited, and approval by named people that an edit takes back (R4).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::{NodeKind, NodeRecord};
use http_body_util::BodyExt;
use rusqlite::Connection;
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

/// A world with the SLO already agreed.
async fn agreed() -> World {
    let w = world(Status::Approved).await;
    let (s, v) = w.create(body()).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    w
}

impl World {
    fn draft_uri(&self) -> String {
        format!("{}/policy-draft", self.slo(SLO))
    }
    fn approval_uri(&self) -> String {
        format!("{}/policy-approval", self.slo(SLO))
    }
    async fn edit(&self, policy: &str, actor: &str) -> (StatusCode, Value) {
        call(
            &self.app,
            "PATCH",
            &self.slo(SLO),
            Some(json!({"actor": actor, "error_budget_policy": policy})),
        )
        .await
    }
    async fn approve(&self, name: &str, role: &str) -> (StatusCode, Value) {
        call(
            &self.app,
            "POST",
            &self.approval_uri(),
            Some(json!({"name": name, "role": role})),
        )
        .await
    }
}

#[tokio::test]
async fn a_draft_covers_what_happens_when_the_budget_is_spent_unspent_escalation_and_review() {
    let w = agreed().await;
    let (s, v) = call(&w.app, "GET", &w.draft_uri(), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let draft = v["draft"].as_str().unwrap();
    assert!(
        !draft.contains('\\'),
        "literal backslash in the draft:\n{draft}"
    );
    let lines: Vec<&str> = draft.lines().collect();
    assert_eq!(lines[0], "Error budget policy for Buy latency", "{draft}");
    for heading in [
        "When the budget is spent",
        "When the budget goes unspent",
        "Escalation",
        "Review",
    ] {
        assert_eq!(
            lines.iter().filter(|l| **l == heading).count(),
            1,
            "heading `{heading}` must be on its own line:\n{draft}"
        );
    }
    let section = |from: &str, to: Option<&str>| -> Vec<String> {
        let start = lines.iter().position(|l| *l == from).unwrap() + 1;
        let end = to.map_or(lines.len(), |t| lines.iter().position(|l| *l == t).unwrap());
        lines[start..end]
            .iter()
            .filter(|l| !l.is_empty())
            .map(|l| l.to_string())
            .collect()
    };
    let spent = section(
        "When the budget is spent",
        Some("When the budget goes unspent"),
    );
    assert_eq!(spent.len(), 2, "{spent:?}");
    assert!(spent[0].starts_with("- Development:"), "{spent:?}");
    assert!(spent[1].starts_with("- Operations:"), "{spent:?}");
    let unspent = section("When the budget goes unspent", Some("Escalation"));
    assert_eq!(unspent.len(), 1, "{unspent:?}");
    assert!(unspent[0].contains("less than half"), "{unspent:?}");
    assert!(unspent[0].contains("raise the target"), "{unspent:?}");
    assert!(unspent[0].contains("change velocity"), "{unspent:?}");
    let review = section("Review", None);
    assert_eq!(review.len(), 1, "{review:?}");
    assert!(review[0].contains("every quarter"), "{review:?}");
}

#[tokio::test]
async fn the_draft_is_written_from_the_slos_own_numbers_and_the_people_who_agreed_it() {
    let w = agreed().await;
    let (_, v) = call(&w.app, "GET", &w.draft_uri(), None).await;
    let draft = v["draft"].as_str().unwrap();
    // 99.5% over 30 days: 0.5% of valid events, 216 minutes of full outage (computed in core).
    assert!(draft.contains("99.5%"), "{draft}");
    assert!(draft.contains("216 minutes"), "{draft}");
    // The three alerts, each on its own line, built from core's table.
    let lines: Vec<&str> = draft.lines().collect();
    let esc = lines.iter().position(|l| *l == "Escalation").unwrap() + 1;
    let alerts = &lines[esc..esc + 3];
    for (line, a) in alerts.iter().zip(sre_core::budget::BURN_ALERTS.iter()) {
        let who = match a.severity {
            sre_core::budget::Severity::Page => "- Page the on-call engineer",
            sre_core::budget::Severity::Ticket => "- Open a ticket for the owning team",
        };
        assert!(line.starts_with(who), "{line}");
        assert!(
            line.contains(&format!("{} times faster", a.burn_rate)),
            "{line}"
        );
    }
    assert!(
        alerts[0].contains("over 1 hour") && alerts[0].contains("last 5 minutes"),
        "{alerts:?}"
    );
    assert!(
        alerts[1].contains("over 6 hours") && alerts[1].contains("last 30 minutes"),
        "{alerts:?}"
    );
    assert!(
        alerts[2].contains("over 3 days") && alerts[2].contains("last 6 hours"),
        "{alerts:?}"
    );
    assert!(
        lines[esc + 3].starts_with("- If the budget is spent, tell Alex Rivera"),
        "{draft}"
    );
    // Who to tell is who agreed it.
    assert!(
        draft.contains("Alex Rivera") && draft.contains("Sam Okafor"),
        "{draft}"
    );
    assert!(
        draft.contains("SRE") && draft.contains("Business"),
        "{draft}"
    );
    // The same SLO gives the same draft.
    let (_, again) = call(&w.app, "GET", &w.draft_uri(), None).await;
    assert_eq!(again["draft"], v["draft"]);
}

#[tokio::test]
async fn a_draft_is_only_offered_for_an_slo_that_exists() {
    let w = agreed().await;
    let (s, v) = call(
        &w.app,
        "GET",
        &format!("{}/policy-draft", w.slo("slo:nope")),
        None,
    )
    .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    let (s, _) = call(
        &w.app,
        "GET",
        "/api/projects/ghost/slos/slo%3Ax/policy-draft",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_new_agreement_has_no_policy_and_no_policy_approvals() {
    let w = agreed().await;
    let (_, v) = call(&w.app, "GET", &w.slo(SLO), None).await;
    assert!(v["error_budget_policy"].is_null());
    assert_eq!(v["policy_approvals"], json!([]));
}

#[tokio::test]
async fn the_policy_can_be_edited_and_is_stored_with_the_slo() {
    let w = agreed().await;
    let (s, v) = w
        .edit(
            "  When the budget is spent, freeze feature releases.  ",
            "Alex Rivera",
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        v["error_budget_policy"],
        "When the budget is spent, freeze feature releases."
    );
    // Read back by id and in the list: stored with the SLO.
    let (_, one) = call(&w.app, "GET", &w.slo(SLO), None).await;
    assert_eq!(one["error_budget_policy"], v["error_budget_policy"]);
    let (_, list) = call(&w.app, "GET", &w.slos(), None).await;
    assert_eq!(
        list["slos"][0]["error_budget_policy"],
        v["error_budget_policy"]
    );
    // Edited again: replaced.
    let (_, v2) = w.edit("Revised.", "Alex Rivera").await;
    assert_eq!(v2["error_budget_policy"], "Revised.");
}

#[tokio::test]
async fn an_edit_is_audited_with_who_made_it_and_what_it_replaced() {
    let w = agreed().await;
    w.edit("First version.", "Alex Rivera").await;
    w.edit("Second version.", "Sam Okafor").await;
    let conn = w.conn();
    let mut stmt = conn
        .prepare("SELECT actor, before_json, after_json FROM audit_log WHERE action = 'slo_policy_edited' ORDER BY id")
        .unwrap();
    let rows: Vec<(String, String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, "Alex Rivera");
    assert!(
        rows[0].1.contains("null") && rows[0].2.contains("First version."),
        "{rows:?}"
    );
    assert_eq!(rows[1].0, "Sam Okafor");
    assert!(
        rows[1].1.contains("First version.") && rows[1].2.contains("Second version."),
        "{rows:?}"
    );
}

#[tokio::test]
async fn an_edit_needs_a_named_actor_and_real_text_and_is_redacted() {
    let w = agreed().await;
    for (policy, actor) in [
        ("Text.", ""),
        ("Text.", "   "),
        ("Text.", "\u{200B}"),
        ("", "Alex"),
        ("   ", "Alex"),
    ] {
        let (s, v) = w.edit(policy, actor).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{policy:?}/{actor:?}: {v}");
        assert_eq!(v["code"], "invalid_request");
    }
    let (s, _) = w.edit(&"x".repeat(4_001), "Alex").await;
    assert_eq!(
        s,
        StatusCode::BAD_REQUEST,
        "too long is refused, not cut short"
    );
    let (s, v) = call(
        &w.app,
        "PATCH",
        &w.slo(SLO),
        Some(json!({"actor": "Alex", "error_budget_policy": "ok", "target": 0.5})),
    )
    .await;
    assert_eq!(
        s,
        StatusCode::BAD_REQUEST,
        "only the policy can be edited here: {v}"
    );
    let (_, v) = w
        .edit(
            "Page it. key sk-proj-FAKEFAKEFAKEFAKE1234567890 end",
            "Alex",
        )
        .await;
    assert!(
        !serde_json::to_string(&v)
            .unwrap()
            .contains("sk-proj-FAKEFAKE")
    );
    let (_, one) = call(&w.app, "GET", &w.slo(SLO), None).await;
    assert!(
        one["error_budget_policy"]
            .as_str()
            .unwrap()
            .starts_with("Page it.")
    );
}

#[tokio::test]
async fn an_edit_leaves_the_target_and_the_agreement_alone() {
    let w = agreed().await;
    let (_, before) = call(&w.app, "GET", &w.slo(SLO), None).await;
    let (_, after) = w.edit("Policy.", "Alex").await;
    assert_eq!(after["slo"], before["slo"]);
    assert_eq!(after["approvals"], before["approvals"]);
    assert_eq!(after["created_at"], before["created_at"]);
}

#[tokio::test]
async fn editing_an_slo_that_does_not_exist_is_a_404() {
    let w = agreed().await;
    let (s, _) = call(
        &w.app,
        "PATCH",
        &w.slo("slo:nope"),
        Some(json!({"actor": "A", "error_budget_policy": "x"})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn named_people_approve_the_policy_and_it_is_recorded() {
    let w = agreed().await;
    w.edit("The policy.", "Alex Rivera").await;
    let (s, v) = w.approve("  Alex Rivera ", "sre").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let a = v["policy_approvals"].as_array().unwrap();
    assert_eq!(a.len(), 1);
    assert_eq!(
        (a[0]["name"].as_str(), a[0]["role"].as_str()),
        (Some("Alex Rivera"), Some("sre"))
    );
    assert!(a[0]["at"].as_i64().unwrap() > 0);
    let (_, v) = w.approve("Sam Okafor", "business").await;
    assert_eq!(v["policy_approvals"].as_array().unwrap().len(), 2);
    // The same person in the same role twice is one approval.
    let (_, v) = w.approve("Sam Okafor", "business").await;
    assert_eq!(v["policy_approvals"].as_array().unwrap().len(), 2);
    // Read back with the SLO, and audited.
    let (_, one) = call(&w.app, "GET", &w.slo(SLO), None).await;
    assert_eq!(one["policy_approvals"].as_array().unwrap().len(), 2);
    let n: i64 = w
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE action = 'slo_policy_approved'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 2);
}

#[tokio::test]
async fn a_policy_cannot_be_approved_before_there_is_one_or_without_a_named_approver() {
    let w = agreed().await;
    let (s, v) = w.approve("Alex Rivera", "sre").await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("conflict")),
        "no policy yet: {v}"
    );
    w.edit("The policy.", "Alex").await;
    for name in ["", "   ", "\u{200B}", "sk-proj-FAKEFAKEFAKEFAKE1234567890"] {
        let (s, v) = w.approve(name, "sre").await;
        assert_eq!(
            (s, v["code"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("approver_required")),
            "{name:?}: {v}"
        );
    }
    let (s, v) = w.approve("Alex", "janitor").await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_request"))
    );
    let (s, _) = call(
        &w.app,
        "POST",
        &w.approval_uri(),
        Some(json!({"name": "A", "role": "sre", "x": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (_, one) = call(&w.app, "GET", &w.slo(SLO), None).await;
    assert_eq!(one["policy_approvals"], json!([]), "nothing was recorded");
}

#[tokio::test]
async fn editing_the_policy_takes_back_the_approvals_because_they_were_for_other_words() {
    let w = agreed().await;
    w.edit("Version one.", "Alex").await;
    w.approve("Alex Rivera", "sre").await;
    w.approve("Sam Okafor", "business").await;
    let (_, v) = w.edit("Version two.", "Alex").await;
    assert_eq!(v["policy_approvals"], json!([]), "{v}");
    // It must be approved again.
    let (_, v) = w.approve("Alex Rivera", "sre").await;
    assert_eq!(v["policy_approvals"].as_array().unwrap().len(), 1);
    // The earlier approvals stay in the audit log.
    let n: i64 = w
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE action = 'slo_policy_approved'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 3);
    // Saving the same words again changes nothing and keeps the approval.
    let (_, same) = w.edit("Version two.", "Alex").await;
    assert_eq!(same["policy_approvals"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn one_projects_policy_is_not_anothers() {
    let w = agreed().await;
    w.edit("Mine.", "Alex").await;
    let (_, p2) = call(
        &w.app,
        "POST",
        "/api/projects",
        Some(json!({"name": "Other"})),
    )
    .await;
    let other = p2["id"].as_str().unwrap();
    let uri = format!("/api/projects/{other}/slos/{}", SLO.replace(':', "%3A"));
    let (s, _) = call(
        &w.app,
        "PATCH",
        &uri,
        Some(json!({"actor": "A", "error_budget_policy": "x"})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(
        &w.app,
        "POST",
        &format!("{uri}/policy-approval"),
        Some(json!({"name": "A", "role": "sre"})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}
