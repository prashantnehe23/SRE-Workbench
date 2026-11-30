//! S4.4 (server side): the component endpoints show rules with their source, confidence and
//! status (a rule that did not verify is shown, not hidden); an edit is a `human` fact checked by the
//! validator; a rejection leaves the stage approvable; nothing changes once the stage is approved.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::{Batch, EdgeKind, EdgeRecord, NodeKind, NodeRecord};
use http_body_util::BodyExt;
use pipeline::validator::GitSource;
use serde_json::{Value, json};
use server::workspace::{FsWorkspace, Workspace};
use sre_core::redact::Redactor;
use sre_core::{
    CallMode, Calls, Component, ComponentKind, Confidence, Evidence, EvidenceLocator, EvidenceRef,
    FactEnvelope, Has, Id, Rule, RuleKind, Service, Source, Stage, Timestamp,
};
use tower::ServiceExt;

const SRC: &str = "package main\n\nfunc chargeCard() error {\n\tresp, err := paymentService.Charge(ctx, req)\n\treturn err\n}\n";
const COMPONENT: &str = "component:checkout.call.payment.Charge";
const GOOD: &str = "rule:llm:checkout.charge.good";
const GHOST: &str = "rule:llm:checkout.charge.ghost";

struct Fx {
    _dir: tempfile::TempDir,
    ws: Arc<FsWorkspace>,
    app: Router,
    repo: PathBuf,
}

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn env(source: Source, evidence: &str, commit: &str) -> FactEnvelope {
    FactEnvelope::new(
        source,
        Confidence::new(0.8).unwrap(),
        EvidenceRef::new(evidence).unwrap(),
        Stage::Code,
        Timestamp(1),
    )
    .with_commit(commit)
}

/// A project whose code stage wrote one component with a verified rule, an unverifiable rule and a
/// call with a timeout, and is awaiting approval. The repository is NOT registered yet.
fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("src/pay.go"), SRC).unwrap();
    std::fs::write(
        repo.join("src/secret.go"),
        "package main\n\nconst key = \"sk-proj-FAKEFAKEFAKEFAKE1234567890\"\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let commit = git(&repo, &["rev-parse", "HEAD"]);

    let ws = Arc::new(FsWorkspace::open(&dir.path().join("data")).unwrap());
    rusqlite::Connection::open(ws.db_path())
        .unwrap()
        .execute(
            "INSERT INTO projects (id, name, created_at) VALUES ('p1', 'demo', 1)",
            [],
        )
        .unwrap();
    let gate = ws.project_gate_without_run("p1").unwrap();
    let engine = gate.engine();
    engine.create_run("run1", "p1", "j1", 1).unwrap();
    engine.start("run1", Stage::Topology, 2).unwrap();
    engine
        .complete("run1", Stage::Topology, &Batch::default(), 3)
        .unwrap();
    engine.approve("run1", Stage::Topology, 4).unwrap();
    engine.start("run1", Stage::Code, 5).unwrap();

    let mut nodes = vec![];
    let mut edges = vec![];
    for name in ["checkout", "payment"] {
        let svc = Service {
            id: id(&format!("service:{name}")),
            name: name.into(),
            envelope: env(Source::Code, "evidence:component", &commit),
        };
        nodes.push(NodeRecord::new(NodeKind::Service, &svc.id, &svc).unwrap());
    }
    let component = Component {
        id: id(COMPONENT),
        service_id: id("service:checkout"),
        name: "Charge".into(),
        kind: ComponentKind::SynchronousCall,
        envelope: env(Source::Code, "evidence:component", &commit),
    };
    nodes.push(NodeRecord::new(NodeKind::Component, &component.id, &component).unwrap());
    let comp_ev = Evidence {
        id: id("evidence:component"),
        locator: EvidenceLocator::Code {
            file: "src/pay.go".into(),
            line_start: 4,
            line_end: 4,
            symbol: Some("Charge".into()),
        },
        envelope: env(Source::Code, "evidence:component", &commit),
    };
    nodes.push(NodeRecord::new(NodeKind::Evidence, &comp_ev.id, &comp_ev).unwrap());
    for (rid, symbol) in [(GOOD, "err"), (GHOST, "noSuchSymbolHere")] {
        let eid = format!("evidence:{rid}");
        let ev = Evidence {
            id: id(&eid),
            locator: EvidenceLocator::Code {
                file: "src/pay.go".into(),
                line_start: 4,
                line_end: 5,
                symbol: Some(symbol.into()),
            },
            envelope: env(Source::Llm, &eid, &commit),
        };
        let rule = Rule {
            id: id(rid),
            component_id: id(COMPONENT),
            kind: RuleKind::ErrorHandling,
            statement: format!("An error from the charge call is returned ({symbol})."),
            envelope: env(Source::Llm, &eid, &commit),
        };
        let has = Has {
            from: id(COMPONENT),
            to: id(rid),
            envelope: env(Source::Llm, &eid, &commit),
        };
        nodes.push(NodeRecord::new(NodeKind::Evidence, &ev.id, &ev).unwrap());
        nodes.push(NodeRecord::new(NodeKind::Rule, &rule.id, &rule).unwrap());
        edges.push(EdgeRecord::new(EdgeKind::Has, &id(COMPONENT), &id(rid), &has).unwrap());
    }
    let secret_ev = Evidence {
        id: id("evidence:secret"),
        locator: EvidenceLocator::Code {
            file: "src/secret.go".into(),
            line_start: 3,
            line_end: 3,
            symbol: Some("key".into()),
        },
        envelope: env(Source::Code, "evidence:secret", &commit),
    };
    nodes.push(NodeRecord::new(NodeKind::Evidence, &secret_ev.id, &secret_ev).unwrap());
    let call = Calls {
        from: id(COMPONENT),
        to: id("service:payment"),
        protocol: "grpc".into(),
        mode: CallMode::Sync,
        call_count: None,
        timeout_ms: Some(1000),
        retries: Some(0),
        envelope: env(Source::Code, "evidence:component", &commit),
    };
    edges.push(EdgeRecord::new(EdgeKind::Calls, &call.from, &call.to, &call).unwrap());
    engine
        .complete("run1", Stage::Code, &Batch { nodes, edges }, 6)
        .unwrap();
    // The validator checks what it can: the good rule verifies, the ghost one stays proposed.
    engine
        .validate_stage("run1", Stage::Code, &GitSource::new(&repo), 7)
        .unwrap();

    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    Fx {
        _dir: dir,
        ws,
        app,
        repo,
    }
}

fn contract() -> Value {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    serde_yaml_ng::from_str(&std::fs::read_to_string(root.join("api/openapi.yaml")).unwrap())
        .unwrap()
}

fn valid_against(schema: &str, instance: &Value) {
    let wrapped = json!({"$ref": format!("#/components/schemas/{schema}"), "components": contract()["components"]});
    let v = jsonschema::validator_for(&wrapped).unwrap();
    let errors: Vec<String> = v.iter_errors(instance).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{errors:?}\n{instance}");
}

async fn send(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let r = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = r.status();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn enc(id: &str) -> String {
    id.replace(':', "%3A")
}
fn component_uri() -> String {
    format!("/api/projects/p1/components/{}", enc(COMPONENT))
}
fn rule_uri(rule: &str) -> String {
    format!("/api/projects/p1/rules/{}", enc(rule))
}
fn edit(statement: &str) -> Value {
    json!({"editor_name": "Alex Rivera", "kind": "fallback", "statement": statement})
}
fn status_of<'a>(detail: &'a Value, rule: &str) -> Option<&'a str> {
    detail["rules"]
        .as_array()?
        .iter()
        .find(|r| r["id"] == rule)?
        .pointer("/body/envelope/status")?
        .as_str()
}

#[tokio::test]
async fn components_are_listed_and_a_component_shows_rules_calls_and_evidence_with_their_status() {
    let f = fx();
    let (s, list) = send(&f.app, "GET", "/api/projects/p1/components", None).await;
    assert_eq!(s, StatusCode::OK, "{list}");
    valid_against("ComponentList", &list);
    assert_eq!(list["components"][0]["id"], COMPONENT);

    let (s, d) = send(&f.app, "GET", &component_uri(), None).await;
    assert_eq!(s, StatusCode::OK, "{d}");
    valid_against("ComponentDetail", &d);
    // Timeout and retries come from the call edge.
    assert_eq!(d["calls"][0]["body"]["timeout_ms"], 1000);
    assert_eq!(d["calls"][0]["body"]["retries"], 0);
    // The rule that verified and the one that did not are both shown, with their status.
    assert_eq!(status_of(&d, GOOD), Some("verified"));
    assert_eq!(status_of(&d, GHOST), Some("proposed"));
    let r = d["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == GOOD)
        .unwrap();
    assert_eq!(r["body"]["envelope"]["source"], "llm");
    // The evidence each cites is there, with a name the UI can show as a file and lines.
    let ev = d["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == format!("evidence:{GOOD}"))
        .unwrap();
    assert_eq!(ev["name"], "src/pay.go:4-5");

    let (s, e) = send(
        &f.app,
        "GET",
        "/api/projects/p1/components/component%3Anope",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{e}");
    valid_against("Error", &e);
}

#[tokio::test]
async fn an_edit_is_a_human_fact_verified_when_the_cited_code_holds() {
    let f = fx();
    f.ws.set_repo("p1", f.repo.clone()).unwrap();
    let (s, out) = send(
        &f.app,
        "PUT",
        &rule_uri(GOOD),
        Some(edit("If the charge fails the order is kept.")),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    valid_against("RuleEdited", &out);
    assert_eq!(out["unverified_reason"], Value::Null);
    assert_eq!(out["rule"]["body"]["envelope"]["source"], "human");
    assert_eq!(out["rule"]["body"]["envelope"]["status"], "verified");
    assert_eq!(out["rule"]["body"]["kind"], "fallback");
    let (_, d) = send(&f.app, "GET", &component_uri(), None).await;
    let r = d["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == GOOD)
        .unwrap();
    assert_eq!(
        r["body"]["statement"],
        "If the charge fails the order is kept."
    );
}

#[tokio::test]
async fn an_edit_stays_proposed_when_the_code_cannot_be_checked_or_does_not_hold() {
    let f = fx();
    // No repository registered.
    let (s, out) = send(&f.app, "PUT", &rule_uri(GOOD), Some(edit("New wording."))).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert!(
        out["unverified_reason"]
            .as_str()
            .unwrap()
            .contains("could not be checked")
    );
    assert_eq!(out["rule"]["body"]["envelope"]["status"], "proposed");
    // Repository registered, but the rule's citation does not hold.
    f.ws.set_repo("p1", f.repo.clone()).unwrap();
    let (_, out) = send(&f.app, "PUT", &rule_uri(GHOST), Some(edit("New wording."))).await;
    assert!(
        out["unverified_reason"]
            .as_str()
            .unwrap()
            .contains("noSuchSymbolHere")
    );
    assert_eq!(out["rule"]["body"]["envelope"]["status"], "proposed");
}

#[tokio::test]
async fn rejecting_a_rule_removes_it_from_the_view_and_the_stage_can_still_be_approved() {
    let f = fx();
    let body = json!({"editor_name": "Alex Rivera", "reason": "The code does not do this."});
    let (s, out) = send(
        &f.app,
        "POST",
        &format!("{}/reject", rule_uri(GHOST)),
        Some(body),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    valid_against("RuleNode", &out);
    assert_eq!(out["body"]["envelope"]["status"], "rejected");
    let (_, d) = send(&f.app, "GET", &component_uri(), None).await;
    assert_eq!(status_of(&d, GHOST), None);
    assert_eq!(status_of(&d, GOOD), Some("verified"));
    // The stage is approved without it.
    let approve = json!({"approver_name": "Alex Rivera", "approver_role": "sre", "comment": null});
    let (s, st) = send(
        &f.app,
        "POST",
        "/api/projects/p1/stages/code/approve",
        Some(approve),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{st}");
    // After approval nothing can be changed.
    let (s, e) = send(&f.app, "PUT", &rule_uri(GOOD), Some(edit("Late."))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert_eq!(e["code"], "conflict");
    let body = json!({"editor_name": "Alex", "reason": null});
    let (s, _) = send(
        &f.app,
        "POST",
        &format!("{}/reject", rule_uri(GOOD)),
        Some(body),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[tokio::test]
async fn bad_requests_and_unknown_rules_get_the_standard_errors() {
    let f = fx();
    for bad in [
        json!({"editor_name": "", "kind": "fallback", "statement": "x"}),
        json!({"editor_name": "Alex", "kind": "fallback", "statement": " "}),
        json!({"editor_name": "Alex", "kind": "fallback", "statement": "x".repeat(2001)}),
    ] {
        let (s, e) = send(&f.app, "PUT", &rule_uri(GOOD), Some(bad)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
        assert_eq!(e["code"], "invalid_request");
        valid_against("Error", &e);
    }
    for bad in [
        json!({"editor_name": "Alex"}),
        json!({"editor_name": "Alex", "kind": "bogus", "statement": "x"}),
        json!({"extra": 1}),
    ] {
        let (s, e) = send(&f.app, "PUT", &rule_uri(GOOD), Some(bad)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    }
    let (s, e) = send(&f.app, "PUT", &rule_uri("rule:nope"), Some(edit("x"))).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{e}");
    let (s, _) = send(
        &f.app,
        "PUT",
        "/api/projects/nope/rules/rule%3Ax",
        Some(edit("x")),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Nothing changed.
    let (_, d) = send(&f.app, "GET", &component_uri(), None).await;
    let r = d["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == GOOD)
        .unwrap();
    assert_eq!(r["body"]["envelope"]["source"], "llm");
}

#[tokio::test]
async fn evidence_resolves_to_the_cited_lines_when_the_repository_is_known_and_to_null_when_not() {
    let f = fx();
    let uri = format!(
        "/api/projects/p1/evidence/{}",
        enc(&format!("evidence:{GOOD}"))
    );
    let (s, out) = send(&f.app, "GET", &uri, None).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    valid_against("EvidenceDetail", &out);
    assert_eq!(out["excerpt"], Value::Null);
    assert_eq!(out["evidence"]["name"], "src/pay.go:4-5");

    f.ws.set_repo("p1", f.repo.clone()).unwrap();
    let (_, out) = send(&f.app, "GET", &uri, None).await;
    valid_against("EvidenceDetail", &out);
    assert_eq!(
        out["excerpt"],
        "4: \tresp, err := paymentService.Charge(ctx, req)\n5: \treturn err"
    );

    let (s, e) = send(
        &f.app,
        "GET",
        "/api/projects/p1/evidence/evidence%3Anope",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{e}");
    valid_against("Error", &e);
    // A component is not evidence.
    let (s, _) = send(
        &f.app,
        "GET",
        &format!("/api/projects/p1/evidence/{}", enc(COMPONENT)),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rejecting_without_a_reason_is_accepted_as_the_contract_says() {
    let f = fx();
    let (s, out) = send(
        &f.app,
        "POST",
        &format!("{}/reject", rule_uri(GHOST)),
        Some(json!({"editor_name": "Alex"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(out["body"]["envelope"]["status"], "rejected");
}

#[tokio::test]
async fn a_secret_on_a_cited_line_never_reaches_the_browser() {
    let f = fx();
    f.ws.set_repo("p1", f.repo.clone()).unwrap();
    let (s, out) = send(
        &f.app,
        "GET",
        "/api/projects/p1/evidence/evidence%3Asecret",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let excerpt = out["excerpt"].as_str().unwrap();
    assert!(excerpt.starts_with("3: const key = "), "{excerpt}");
    assert!(!excerpt.contains("FAKEFAKE"), "{excerpt}");
}

/// The redactor of a configured key, with no model behind it.
struct KeyedRedactor(Redactor);

impl server::models::Models for KeyedRedactor {
    fn for_stage(
        &self,
        _engine: &Arc<pipeline::stage::StageEngine>,
        _run_id: &str,
        _stage: sre_core::Stage,
    ) -> Result<server::models::StageModel, server::models::ModelsError> {
        Err(server::models::ModelsError("no model in this test".into()))
    }
    fn redactor(&self) -> Redactor {
        self.0.clone()
    }
}

/// R12 (found by S12.1): a configured key typed into a rule edit (the statement or the editor's name)
/// is removed before the rule is stored or audited. The key matches no built-in pattern.
#[tokio::test]
async fn a_configured_key_typed_into_a_rule_edit_is_not_stored() {
    const KEY: &str = "plainKEYnoPattern7Q4xZ9";
    assert_eq!(Redactor::standard().redact(KEY), KEY);
    let f = fx();
    f.ws.set_models(Arc::new(KeyedRedactor(
        Redactor::standard().with_secret(KEY),
    )))
    .unwrap();
    let (s, out) = send(
        &f.app,
        "PUT",
        &rule_uri(GOOD),
        Some(
            json!({"editor_name": format!("Alex {KEY}"), "kind": "fallback",
                    "statement": format!("If the charge fails the order is kept {KEY}.")}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let graph = f.ws.project_graph("p1").unwrap();
    let rule = graph
        .get_node(&sre_core::Id::new(GOOD).unwrap())
        .unwrap()
        .unwrap();
    assert!(
        rule.body["statement"]
            .as_str()
            .unwrap()
            .starts_with("If the charge fails the order is kept"),
        "{}",
        rule.body
    );
    assert!(!rule.body.to_string().contains(KEY), "{}", rule.body);
    let sql = rusqlite::Connection::open(f.ws.db_path()).unwrap();
    let mut st = sql
        .prepare("SELECT actor || '|' || COALESCE(before_json, '') || '|' || COALESCE(after_json, '') FROM audit_log")
        .unwrap();
    let rows: Vec<String> = st
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!rows.is_empty());
    for row in rows {
        assert!(!row.contains(KEY), "{row}");
    }
}
