//! S4.4 (pipeline side): a person edits or rejects a rule. An edit is a `human` fact that goes
//! through the validator (R2); a rejection takes the rule out of the stage; both are audited and
//! only allowed while the code stage awaits approval.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use graph::{Batch, EdgeKind, EdgeRecord, FactKey, NodeKind, NodeRecord};
use pipeline::gate::{Decision, Gate, Role, Verdict as GateVerdict};
use pipeline::rules::{RuleEdit, RuleEditError, edit_rule, reject_rule};
use pipeline::stage::{StageEngine, StageStatus};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use pipeline::validator::GitSource;
use sre_core::{
    Component, ComponentKind, Confidence, Evidence, EvidenceLocator, EvidenceRef, FactEnvelope,
    Has, Id, Rule, RuleKind, Source, Stage, Status, Timestamp,
};
use tempfile::TempDir;

const NOW: i64 = 1_800_000_000_000;
const SRC: &str = "package main\n\nfunc chargeCard() error {\n\tresp, err := paymentService.Charge(ctx, req)\n\treturn err\n}\n";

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

struct World {
    _dir: TempDir,
    repo: PathBuf,
    engine: Arc<StageEngine>,
}

const RULE: &str = "rule:llm:checkout.charge.1";
const EVIDENCE: &str = "evidence:rule:llm:checkout.charge.1";
const COMPONENT: &str = "component:checkout.call.payment.Charge";

/// A code stage that has written one component with one rule citing `symbol` on lines 4 to 5 of a
/// real repository, and is awaiting approval.
fn world(symbol: &str) -> World {
    world_until(symbol, 2)
}

/// `until`: 0 leaves the code stage pending, 1 leaves it running, 2 completes it.
fn world_until(symbol: &str, until: u8) -> World {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("src/pay.go"), SRC).unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let commit = git(&repo, &["rev-parse", "HEAD"]);

    let conn = open_with(
        &StoreFiles {
            db: &dir.path().join("w.db"),
            graph: None,
            backup_dir: &dir.path().join("b"),
        },
        MIGRATIONS,
        "20261128T000000Z",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('p1','demo',1)",
        [],
    )
    .unwrap();
    let graph = Arc::new(graph::sqlite::SqliteGraph::open(&dir.path().join("g.sqlite")).unwrap());
    let engine = Arc::new(StageEngine::new(conn, graph));
    engine.create_run("run1", "p1", "j1", 1).unwrap();
    engine.start("run1", Stage::Topology, 2).unwrap();
    engine
        .complete("run1", Stage::Topology, &Batch::default(), 3)
        .unwrap();
    engine.approve("run1", Stage::Topology, 4).unwrap();
    if until == 0 {
        return World {
            _dir: dir,
            repo,
            engine,
        };
    }
    engine.start("run1", Stage::Code, 5).unwrap();
    if until == 1 {
        return World {
            _dir: dir,
            repo,
            engine,
        };
    }

    let component = Component {
        id: id(COMPONENT),
        service_id: id("service:checkout"),
        name: "Charge".into(),
        kind: ComponentKind::SynchronousCall,
        envelope: env(Source::Code, EVIDENCE, &commit),
    };
    let evidence = Evidence {
        id: id(EVIDENCE),
        locator: EvidenceLocator::Code {
            file: "src/pay.go".into(),
            line_start: 4,
            line_end: 5,
            symbol: Some(symbol.into()),
        },
        envelope: env(Source::Llm, EVIDENCE, &commit),
    };
    let rule = Rule {
        id: id(RULE),
        component_id: id(COMPONENT),
        kind: RuleKind::ErrorHandling,
        statement: "An error from the charge call is returned.".into(),
        envelope: env(Source::Llm, EVIDENCE, &commit),
    };
    let has = Has {
        from: id(COMPONENT),
        to: id(RULE),
        envelope: env(Source::Llm, EVIDENCE, &commit),
    };
    let batch = Batch {
        nodes: vec![
            NodeRecord::new(NodeKind::Component, &component.id, &component).unwrap(),
            NodeRecord::new(NodeKind::Evidence, &evidence.id, &evidence).unwrap(),
            NodeRecord::new(NodeKind::Rule, &rule.id, &rule).unwrap(),
        ],
        edges: vec![EdgeRecord::new(EdgeKind::Has, &id(COMPONENT), &id(RULE), &has).unwrap()],
    };
    engine.complete("run1", Stage::Code, &batch, 6).unwrap();
    World {
        _dir: dir,
        repo,
        engine,
    }
}

fn rule(w: &World) -> (Status, Rule) {
    let n = w.engine.graph().get_node(&id(RULE)).unwrap().unwrap();
    (n.status, serde_json::from_value(n.body).unwrap())
}

fn audit_actions(w: &World) -> Vec<(String, String)> {
    let sql = rusqlite::Connection::open(w._dir.path().join("w.db")).unwrap();
    let mut q = sql
        .prepare("SELECT actor, action FROM audit_log WHERE action LIKE 'edit_rule%' OR action LIKE 'reject_rule%' ORDER BY id")
        .unwrap();
    q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn edit(statement: &str) -> RuleEdit {
    RuleEdit {
        statement: statement.into(),
        kind: RuleKind::Fallback,
    }
}

#[test]
fn an_edit_becomes_a_human_fact_and_the_validator_verifies_it_against_the_cited_code() {
    let w = world("err");
    let git = GitSource::new(&w.repo);
    let done = edit_rule(
        &w.engine,
        "run1",
        &id(RULE),
        &edit("If the charge fails the order is kept and retried later."),
        "Alex Rivera",
        Some(&git),
        NOW,
    )
    .unwrap();
    assert_eq!(done.unverified, None);
    let (status, r) = rule(&w);
    assert_eq!(status, Status::Verified);
    assert_eq!(r.envelope.source, Source::Human);
    assert_eq!(r.kind, RuleKind::Fallback);
    assert_eq!(
        r.statement,
        "If the charge fails the order is kept and retried later."
    );
    assert_eq!(
        audit_actions(&w),
        vec![("Alex Rivera".into(), "edit_rule".into())]
    );
}

#[test]
fn without_code_to_check_an_edit_stays_proposed_and_says_why() {
    let w = world("err");
    let done = edit_rule(
        &w.engine,
        "run1",
        &id(RULE),
        &edit("New wording."),
        "Alex",
        None,
        NOW,
    )
    .unwrap();
    assert!(done.unverified.unwrap().contains("could not be checked"));
    let (status, r) = rule(&w);
    assert_eq!(status, Status::Proposed);
    assert_eq!(r.envelope.source, Source::Human);
}

#[test]
fn an_edit_whose_evidence_does_not_hold_is_not_verified() {
    let w = world("noSuchSymbolHere");
    let git = GitSource::new(&w.repo);
    let done = edit_rule(
        &w.engine,
        "run1",
        &id(RULE),
        &edit("New wording."),
        "Alex",
        Some(&git),
        NOW,
    )
    .unwrap();
    assert!(done.unverified.unwrap().contains("noSuchSymbolHere"));
    assert_eq!(rule(&w).0, Status::Proposed);
}

#[test]
fn what_a_person_types_is_redacted() {
    let w = world("err");
    let git = GitSource::new(&w.repo);
    edit_rule(
        &w.engine,
        "run1",
        &id(RULE),
        &edit("Uses key sk-proj-FAKEFAKEFAKEFAKE1234567890 to charge."),
        "Alex",
        Some(&git),
        NOW,
    )
    .unwrap();
    assert!(!rule(&w).1.statement.contains("FAKEFAKE"));
}

#[test]
fn bad_input_and_unknown_rules_are_refused() {
    let w = world("err");
    let git = GitSource::new(&w.repo);
    let try_edit = |rid: &str, text: &str, who: &str| {
        edit_rule(
            &w.engine,
            "run1",
            &id(rid),
            &edit(text),
            who,
            Some(&git),
            NOW,
        )
        .unwrap_err()
    };
    assert!(matches!(
        try_edit(RULE, "  ", "Alex"),
        RuleEditError::Invalid(_)
    ));
    assert!(matches!(
        try_edit(RULE, &"x".repeat(2001), "Alex"),
        RuleEditError::Invalid(_)
    ));
    assert!(matches!(
        try_edit(RULE, "ok", " "),
        RuleEditError::Invalid(_)
    ));
    assert!(matches!(
        try_edit("rule:nope", "ok", "Alex"),
        RuleEditError::NotFound(_)
    ));
    // A component is not a rule.
    assert!(matches!(
        try_edit(COMPONENT, "ok", "Alex"),
        RuleEditError::NotFound(_)
    ));
    assert_eq!(
        rule(&w).1.statement,
        "An error from the charge call is returned."
    );
    assert!(audit_actions(&w).is_empty());
}

#[test]
fn rejecting_a_rule_takes_it_out_of_the_stage_and_the_stage_can_still_be_approved() {
    let w = world("err");
    let rejected = reject_rule(&w.engine, "run1", &id(RULE), "Alex", Some("wrong"), NOW).unwrap();
    assert_eq!(rejected.status, Status::Rejected);
    for key in [
        FactKey::Node(id(EVIDENCE)),
        FactKey::Edge(graph::EdgeKey::new(EdgeKind::Has, id(COMPONENT), id(RULE))),
    ] {
        let status = match &key {
            FactKey::Node(n) => w.engine.graph().get_node(n).unwrap().unwrap().status,
            FactKey::Edge(k) => w.engine.graph().get_edge(k).unwrap().unwrap().status,
        };
        assert_eq!(status, Status::Rejected, "{key}");
    }
    assert!(
        !w.engine
            .intent_keys("run1", Stage::Code)
            .unwrap()
            .iter()
            .any(|k| k.to_string().contains(RULE))
    );
    // The rest of the stage is untouched and can be approved.
    assert_eq!(
        w.engine
            .graph()
            .get_node(&id(COMPONENT))
            .unwrap()
            .unwrap()
            .status,
        Status::Proposed
    );
    let gate = Gate::new(w.engine.clone());
    gate.decide(
        "run1",
        Stage::Code,
        &Decision {
            verdict: GateVerdict::Approve,
            approver_name: "Alex".into(),
            approver_role: Role::Sre,
            comment: None,
        },
        NOW,
    )
    .unwrap();
    assert_eq!(
        w.engine
            .graph()
            .get_node(&id(COMPONENT))
            .unwrap()
            .unwrap()
            .status,
        Status::Approved
    );
    assert_eq!(
        w.engine
            .graph()
            .get_node(&id(RULE))
            .unwrap()
            .unwrap()
            .status,
        Status::Rejected
    );
    assert_eq!(
        audit_actions(&w),
        vec![("Alex".into(), "reject_rule".into())]
    );
    // It cannot be rejected or edited again.
    assert!(matches!(
        reject_rule(&w.engine, "run1", &id(RULE), "Alex", None, NOW).unwrap_err(),
        RuleEditError::NotEditable(_) | RuleEditError::NotFound(_)
    ));
}

#[test]
fn rules_cannot_be_changed_once_the_stage_is_approved_or_while_it_is_not_awaiting() {
    let w = world("err");
    let git = GitSource::new(&w.repo);
    let gate = Gate::new(w.engine.clone());
    gate.decide(
        "run1",
        Stage::Code,
        &Decision {
            verdict: GateVerdict::Approve,
            approver_name: "Alex".into(),
            approver_role: Role::Sre,
            comment: None,
        },
        NOW,
    )
    .unwrap();
    let e = edit_rule(
        &w.engine,
        "run1",
        &id(RULE),
        &edit("late"),
        "Alex",
        Some(&git),
        NOW,
    )
    .unwrap_err();
    assert!(
        matches!(e, RuleEditError::NotEditable(StageStatus::Approved)),
        "{e}"
    );
    let e = reject_rule(&w.engine, "run1", &id(RULE), "Alex", None, NOW).unwrap_err();
    assert!(
        matches!(e, RuleEditError::NotEditable(StageStatus::Approved)),
        "{e}"
    );
    assert_eq!(rule(&w).0, Status::Approved);
    assert!(audit_actions(&w).is_empty());
}

#[test]
fn nothing_can_be_changed_while_the_code_stage_is_pending_or_running() {
    for (until, want) in [(0u8, StageStatus::Pending), (1, StageStatus::Running)] {
        let w = world_until("err", until);
        let git = GitSource::new(&w.repo);
        let e = edit_rule(
            &w.engine,
            "run1",
            &id(RULE),
            &edit("x"),
            "Alex",
            Some(&git),
            NOW,
        )
        .unwrap_err();
        assert!(
            matches!(e, RuleEditError::NotEditable(s) if s == want),
            "{e}"
        );
        let e = reject_rule(&w.engine, "run1", &id(RULE), "Alex", None, NOW).unwrap_err();
        assert!(
            matches!(e, RuleEditError::NotEditable(s) if s == want),
            "{e}"
        );
        assert!(audit_actions(&w).is_empty());
    }
}

#[test]
fn a_rejected_rule_cannot_be_rejected_or_edited_again() {
    let w = world("err");
    let git = GitSource::new(&w.repo);
    reject_rule(&w.engine, "run1", &id(RULE), "Alex", None, NOW).unwrap();
    let e = reject_rule(&w.engine, "run1", &id(RULE), "Alex", None, NOW).unwrap_err();
    assert!(matches!(e, RuleEditError::NotFound(_)), "{e}");
    let e = edit_rule(
        &w.engine,
        "run1",
        &id(RULE),
        &edit("x"),
        "Alex",
        Some(&git),
        NOW,
    )
    .unwrap_err();
    assert!(matches!(e, RuleEditError::NotFound(_)), "{e}");
}

#[test]
fn what_is_typed_into_the_audit_log_is_redacted_and_bounded() {
    let w = world("err");
    let key = "sk-proj-FAKEFAKEFAKEFAKE1234567890";
    reject_rule(
        &w.engine,
        "run1",
        &id(RULE),
        &format!("Alex {key}"),
        Some(&format!("{key} {}", "y".repeat(2000))),
        NOW,
    )
    .unwrap();
    let sql = rusqlite::Connection::open(w._dir.path().join("w.db")).unwrap();
    let (actor, after): (String, String) = sql
        .query_row(
            "SELECT actor, after_json FROM audit_log WHERE action = 'reject_rule'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        !actor.contains("FAKEFAKE") && !after.contains("FAKEFAKE"),
        "{actor} {after}"
    );
    assert!(after.len() < 700, "{}", after.len());
    // An editor name that is far too long is refused.
    let w = world("err");
    let e = reject_rule(&w.engine, "run1", &id(RULE), &"n".repeat(101), None, NOW).unwrap_err();
    assert!(matches!(e, RuleEditError::Invalid(_)), "{e}");
}

#[test]
fn a_change_is_audited_even_when_the_check_of_the_cited_code_fails() {
    let w = world("err");
    // A "repository" git cannot read: the validator cannot make its check.
    let broken = GitSource::new(w._dir.path().join("not-a-repo"));
    let result = edit_rule(
        &w.engine,
        "run1",
        &id(RULE),
        &edit("New wording."),
        "Alex",
        Some(&broken),
        NOW,
    );
    let actions: Vec<String> = audit_actions(&w).into_iter().map(|(_, a)| a).collect();
    assert!(actions.contains(&"edit_rule".to_owned()), "{actions:?}");
    match result {
        Err(_) => assert!(
            actions.contains(&"edit_rule_check_failed".to_owned()),
            "{actions:?}"
        ),
        // If git reports the file as simply absent, the edit is unverified, with the reason.
        Ok(done) => assert!(done.unverified.is_some()),
    }
    assert_eq!(rule(&w).1.envelope.source, Source::Human);
}

#[test]
fn an_edit_racing_an_approval_never_leaves_an_unreadable_fact_in_an_approved_stage() {
    for _ in 0..20 {
        let w = world("err");
        let engine = w.engine.clone();
        let gate = Arc::new(Gate::new(w.engine.clone()));
        let approver = {
            let gate = gate.clone();
            std::thread::spawn(move || {
                gate.decide(
                    "run1",
                    Stage::Code,
                    &Decision {
                        verdict: GateVerdict::Approve,
                        approver_name: "Alex".into(),
                        approver_role: Role::Sre,
                        comment: None,
                    },
                    NOW,
                )
            })
        };
        let git = GitSource::new(&w.repo);
        for _ in 0..30 {
            let _ = edit_rule(
                &engine,
                "run1",
                &id(RULE),
                &edit("racing"),
                "Alex",
                Some(&git),
                NOW,
            );
        }
        // The approval may be refused if an edit left a fact it cannot approve; either way the
        // stage's facts are consistent with the stage's state.
        let approved = approver.join().unwrap().is_ok();
        let status = rule(&w).0;
        if approved {
            assert_eq!(status, Status::Approved);
        } else {
            assert_ne!(status, Status::Approved);
        }
    }
}
