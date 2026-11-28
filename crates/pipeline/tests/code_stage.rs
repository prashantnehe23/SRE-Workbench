//! S4.2: the code stage turns structural findings into facts: components, call edges with timeouts,
//! and rules, each with the commit and evidence the validator can check (R1, R2, R3).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use graph::{EdgeKey, EdgeKind, NodeKind, StoredFact};
use ingest::manifest::{declared, parse_compose, parse_proto};
use ingest::repo::scan;
use pipeline::code_stage::{CodeStageError, build, extract_repo, run_code_stage};
use pipeline::reconcile::run_topology_stage;
use pipeline::stage::{StageEngine, StageStatus};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use pipeline::validator::{GitSource, Verdict};
use sre_core::{CallMode, Calls, Component, Id, Rule, RuleKind, Source, Stage, Status, Timestamp};
use tempfile::TempDir;

const NOW: i64 = 1_764_345_600_000;

struct World {
    _dir: TempDir,
    engine: Arc<StageEngine>,
    repo: PathBuf,
    commit: String,
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/otel-demo")
}

/// A project whose topology stage has run on the fixture, so the services are in the graph.
fn world() -> World {
    let dir = TempDir::new().unwrap();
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
    engine
        .create_run("run1", "p1", "journey:checkout", 1)
        .unwrap();

    let repo = root().join("repo");
    assert!(
        repo.join("compose.yaml").exists(),
        "the demo repository is missing: run scripts/fetch-fixture.sh $(cat fixtures/otel-demo/COMMIT)"
    );
    let read = |f: &str| std::fs::read_to_string(repo.join(f)).unwrap();
    let compose = [
        parse_compose(&read("compose.yaml"), "compose.yaml").unwrap(),
        parse_compose(&read("compose.full.yaml"), "compose.full.yaml").unwrap(),
    ];
    let protos = [parse_proto(&read("pb/demo.proto"), "pb/demo.proto").unwrap()];
    let m = declared(&compose, &protos, Timestamp(NOW));
    let mut sql = rusqlite::Connection::open(dir.path().join("w.db")).unwrap();
    telemetry::import::import_file(&mut sql, &root().join("traces.otlp.json")).unwrap();
    let t = telemetry::topology::derive(&sql, Timestamp(NOW)).unwrap();
    run_topology_stage(&engine, "run1", "p1", &m, &t, NOW).unwrap();
    // The topology stage must be approved before the next one starts (R4).
    engine.approve("run1", Stage::Topology, NOW).unwrap();

    let s = scan(&repo, &compose).unwrap();
    World {
        _dir: dir,
        engine,
        repo,
        commit: s.commit,
    }
}

fn run(w: &World) -> pipeline::code_stage::CodeReport {
    let compose: Vec<_> = {
        let read = |f: &str| std::fs::read_to_string(w.repo.join(f)).unwrap();
        vec![
            parse_compose(&read("compose.yaml"), "compose.yaml").unwrap(),
            parse_compose(&read("compose.full.yaml"), "compose.full.yaml").unwrap(),
        ]
    };
    let s = scan(&w.repo, &compose).unwrap();
    run_code_stage(&w.engine, "run1", &w.repo, &s, NOW).unwrap()
}

fn node<T: serde::de::DeserializeOwned>(w: &World, id: &str) -> Option<T> {
    w.engine
        .graph()
        .get_node(&Id::new(id).unwrap())
        .unwrap()
        .map(|n| serde_json::from_value(n.body).unwrap())
}

#[test]
fn the_checkout_call_to_payment_and_the_payment_charge_handler_are_found() {
    let w = world();
    let report = run(&w);
    assert_eq!(
        w.engine.status("run1", Stage::Code).unwrap().status,
        StageStatus::AwaitingApproval
    );
    assert!(report.files >= 10, "{report:?}");

    // checkout's call to payment: a component under the checkout service...
    let c: Component = node(&w, "component:checkout.call.payment.Charge").expect("component");
    assert_eq!(c.service_id.as_str(), "service:checkout");
    assert_eq!(c.name, "checkout → payment: Charge");
    // ...with a CALLS edge to the payment service, gRPC and synchronous.
    let e = w
        .engine
        .graph()
        .get_edge(&EdgeKey::new(
            EdgeKind::Calls,
            c.id.clone(),
            Id::new("service:payment").unwrap(),
        ))
        .unwrap()
        .expect("edge");
    let calls: Calls = serde_json::from_value(e.body).unwrap();
    assert_eq!(
        (calls.protocol.as_str(), calls.mode, calls.timeout_ms),
        ("grpc", CallMode::Sync, None)
    );

    // payment's charge handler.
    let h: Component = node(&w, "component:payment.handler.charge").expect("handler component");
    assert_eq!(h.service_id.as_str(), "service:payment");
    assert_eq!(h.kind, sre_core::ComponentKind::Compute);
}

fn components(w: &World) -> Vec<Component> {
    w.engine
        .graph()
        .list_by_status(Status::Proposed)
        .unwrap()
        .into_iter()
        .filter_map(|f| match f {
            StoredFact::Node(n) if n.kind == NodeKind::Component => {
                Some(serde_json::from_value(n.body).unwrap())
            }
            _ => None,
        })
        .collect()
}

fn rules_of(w: &World, component: &Id) -> Vec<Rule> {
    w.engine
        .graph()
        .list_by_status(Status::Proposed)
        .unwrap()
        .into_iter()
        .filter_map(|f| match f {
            StoredFact::Node(n) if n.kind == NodeKind::Rule => {
                Some(serde_json::from_value::<Rule>(n.body).unwrap())
            }
            _ => None,
        })
        .filter(|r| &r.component_id == component)
        .collect()
}

#[test]
fn a_timeout_is_an_edge_property_and_a_rule_with_its_own_evidence() {
    let w = world();
    run(&w);
    let all = components(&w);
    let c = all
        .iter()
        .find(|c| c.name == "checkout → email: POST /send_order_confirmation")
        .expect("email call component");
    let e = w
        .engine
        .graph()
        .get_edge(&EdgeKey::new(
            EdgeKind::Calls,
            c.id.clone(),
            Id::new("service:email").unwrap(),
        ))
        .unwrap()
        .unwrap();
    let calls: Calls = serde_json::from_value(e.body).unwrap();
    assert_eq!(
        (calls.protocol.as_str(), calls.timeout_ms),
        ("http", Some(1000))
    );
    let timeout = rules_of(&w, &c.id)
        .into_iter()
        .find(|r| r.kind == RuleKind::Timeout)
        .expect("timeout rule");
    assert!(
        timeout.statement.contains("1 s") && timeout.statement.contains("emailRequestTimeout"),
        "{}",
        timeout.statement
    );
    // The payment call has no timeout rule and no timeout on its edge: none was found.
    let pay = all
        .iter()
        .find(|c| c.name == "checkout → payment: Charge")
        .unwrap();
    assert!(
        rules_of(&w, &pay.id)
            .iter()
            .all(|r| r.kind != RuleKind::Timeout)
    );
}

#[test]
fn what_happens_to_errors_becomes_rules_in_words() {
    let w = world();
    run(&w);
    let rules: Vec<Rule> = w
        .engine
        .graph()
        .list_by_status(Status::Proposed)
        .unwrap()
        .into_iter()
        .filter_map(|f| match f {
            StoredFact::Node(n) if n.kind == NodeKind::Rule => {
                Some(serde_json::from_value(n.body).unwrap())
            }
            _ => None,
        })
        .collect();
    let has = |needle: &str| {
        rules
            .iter()
            .any(|r| r.kind == RuleKind::ErrorHandling && r.statement.contains(needle))
    };
    assert!(
        has("In `chargeCard`, an error from the Charge call is returned to the caller."),
        "{:#?}",
        rules.iter().map(|r| &r.statement).collect::<Vec<_>>()
    );
    // The cart is emptied with the error dropped; the email failure is only logged.
    assert!(has(
        "`PlaceOrder` receives that error (from the EmptyCart call, passed up) and it is ignored."
    ));
    assert!(has(
        "`PlaceOrder` receives that error (from the POST /send_order_confirmation call, passed up) and it is only logged, and the work carries on."
    ));
    assert!(has(
        "In `sendToPostProcessor`, an error from the publish call is only logged, and the work carries on."
    ));
}

#[test]
fn every_fact_is_proposed_from_code_with_the_commit_and_the_stage() {
    let w = world();
    run(&w);
    let mut checked = 0;
    for f in w.engine.graph().list_by_status(Status::Proposed).unwrap() {
        let (body, kind) = match f {
            StoredFact::Node(n) => (n.body, n.kind.as_str().to_owned()),
            StoredFact::Edge(e) => (e.body, e.kind.as_str().to_owned()),
        };
        let env = &body["envelope"];
        if env["stage"] != "code" {
            continue; // the topology stage's facts are not under test here
        }
        assert_eq!(env["source"], "code", "{kind}");
        assert_eq!(
            env["commit"],
            w.commit.as_str(),
            "{kind}: R1 needs the commit on every fact"
        );
        assert_eq!(env["status"], "proposed");
        checked += 1;
    }
    assert!(checked > 50, "{checked}");
}

#[test]
fn the_validator_verifies_the_code_facts_against_the_commit() {
    // R2 end to end: every citation is checked against the file at the commit.
    let w = world();
    run(&w);
    let git = GitSource::new(&w.repo);
    let results = w
        .engine
        .validate_stage("run1", Stage::Code, &git, NOW)
        .unwrap();
    let unverified: Vec<String> = results
        .iter()
        .filter_map(|r| match &r.verdict {
            Verdict::Unverified { reason } => Some(format!("{}: {reason}", r.fact)),
            _ => None,
        })
        .collect();
    assert!(unverified.is_empty(), "unverified: {unverified:#?}");
    assert!(results.len() > 50);
    // An evidence node is verified along with the fact that cites it, so it then reports as
    // skipped: the property that matters is that no code fact is left merely proposed.
    let still_proposed = |status: Status| {
        w.engine
            .graph()
            .list_by_status(status)
            .unwrap()
            .into_iter()
            .filter(|f| match f {
                StoredFact::Node(n) => n.body["envelope"]["stage"] == "code",
                StoredFact::Edge(e) => e.body["envelope"]["stage"] == "code",
            })
            .count()
    };
    assert_eq!(still_proposed(Status::Proposed), 0);
    assert!(still_proposed(Status::Verified) > 100);
}

#[test]
fn a_dirty_checkout_is_refused() {
    let w = world();
    let compose = vec![
        parse_compose(
            &std::fs::read_to_string(w.repo.join("compose.yaml")).unwrap(),
            "compose.yaml",
        )
        .unwrap(),
    ];
    let mut s = scan(&w.repo, &compose).unwrap();
    s.dirty = true;
    let err = run_code_stage(&w.engine, "run1", &w.repo, &s, NOW).unwrap_err();
    assert!(matches!(err, CodeStageError::DirtyCheckout { .. }), "{err}");
    assert_eq!(
        w.engine.status("run1", Stage::Code).unwrap().status,
        StageStatus::Pending,
        "the stage did not start"
    );
}

#[test]
fn services_that_are_not_in_the_graph_get_nothing_attached() {
    let w = world();
    let compose = vec![
        parse_compose(
            &std::fs::read_to_string(w.repo.join("compose.yaml")).unwrap(),
            "compose.yaml",
        )
        .unwrap(),
    ];
    let s = scan(&w.repo, &compose).unwrap();
    let found = extract_repo(&w.repo, &s).unwrap().findings;
    let (batch, report) = build(&s, &found, &|name| name == "checkout", Timestamp(NOW));
    assert!(
        batch
            .nodes
            .iter()
            .all(|n| n.id.as_str().contains("checkout") || n.id.as_str().starts_with("evidence:")),
        "{:?}",
        batch
            .nodes
            .iter()
            .map(|n| n.id.as_str())
            .collect::<Vec<_>>()
    );
    assert!(report.services_not_in_graph.contains(&"payment".to_owned()));
    // Calls to services that are not in the graph keep their component but have no edge.
    assert!(
        report
            .unresolved_targets
            .iter()
            .any(|t| t.contains("Charge")),
        "{:?}",
        report.unresolved_targets
    );
    assert!(
        !batch
            .edges
            .iter()
            .any(|e| e.kind == EdgeKind::Calls && e.to.as_str() == "service:payment")
    );
}

#[test]
fn building_twice_gives_the_same_facts() {
    let w = world();
    let compose = vec![
        parse_compose(
            &std::fs::read_to_string(w.repo.join("compose.yaml")).unwrap(),
            "compose.yaml",
        )
        .unwrap(),
    ];
    let s = scan(&w.repo, &compose).unwrap();
    let found = extract_repo(&w.repo, &s).unwrap().findings;
    let (a, _) = build(&s, &found, &|_| true, Timestamp(NOW));
    let (b, _) = build(&s, &found, &|_| true, Timestamp(NOW));
    let ids = |b: &graph::Batch| {
        (
            b.nodes
                .iter()
                .map(|n| n.id.as_str().to_owned())
                .collect::<Vec<_>>(),
            b.edges
                .iter()
                .map(|e| e.key().to_string())
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(ids(&a), ids(&b));
    // No two nodes share an id (R18).
    let (nodes, _) = ids(&a);
    let unique: std::collections::BTreeSet<&String> = nodes.iter().collect();
    assert_eq!(unique.len(), nodes.len());
    let _ = Source::Code;
}

// ---- the stage on synthetic findings: behaviours the fixture cannot show

use analysis::{Action, CallKind, Extraction, Handling, Loc, OutboundCall, Timeout};
use ingest::repo::{MappedService, Mapping, RepoScan, SecretLocation};

fn loc(file: &str, line: u32) -> Loc {
    Loc {
        file: file.into(),
        line_start: line,
        line_end: line,
    }
}

fn call(
    function: &str,
    method: &str,
    line: u32,
    timeout_ms: Option<u64>,
    action: Action,
) -> OutboundCall {
    OutboundCall {
        function: function.into(),
        client: "c".into(),
        method: method.into(),
        kind: CallKind::Grpc,
        target_hint: Some("payment".into()),
        loc: loc("src/a/main.go", line),
        symbol: format!("c.{method}"),
        timeout: timeout_ms.map(|ms| Timeout {
            millis: Some(ms),
            expr: format!("{ms}ms"),
            loc: loc("src/a/main.go", line),
            symbol: "WithTimeout".into(),
        }),
        retries: None,
        handling: vec![Handling {
            function: function.into(),
            depth: 0,
            action,
            loc: loc("src/a/main.go", line + 1),
            symbol: "if err != nil".into(),
        }],
    }
}

fn fake_scan(secrets: Vec<SecretLocation>) -> RepoScan {
    RepoScan {
        commit: "a".repeat(40),
        dirty: false,
        services: vec![MappedService {
            service: "a".into(),
            dir: "src/a".into(),
            how: Mapping::DirectoryName,
            note: String::new(),
        }],
        unmapped_dirs: vec![],
        services_without_code: vec![],
        secrets,
        skipped: vec![],
        unscanned: vec![],
    }
}

fn extraction(calls: Vec<OutboundCall>) -> Vec<(String, Extraction)> {
    vec![(
        "a".into(),
        Extraction {
            file: "src/a/main.go".into(),
            handlers: vec![],
            calls,
        },
    )]
}

fn all_services(_: &str) -> bool {
    true
}

fn rule_statements(b: &graph::Batch) -> Vec<String> {
    b.nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Rule)
        .map(|n| {
            serde_json::from_value::<Rule>(n.body.clone())
                .unwrap()
                .statement
        })
        .collect()
}

#[test]
fn the_same_method_called_in_two_places_keeps_what_each_place_does_with_the_error() {
    let findings = extraction(vec![
        call("first", "Charge", 10, Some(1000), Action::Returned),
        call("second", "Charge", 40, Some(5000), Action::LoggedOnly),
    ]);
    let (batch, _) = build(&fake_scan(vec![]), &findings, &all_services, Timestamp(NOW));
    let components = batch
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Component)
        .count();
    assert_eq!(
        components, 1,
        "one component per service, target and method"
    );
    let statements = rule_statements(&batch);
    assert!(
        statements
            .iter()
            .any(|s| s.contains("In `first`") && s.contains("returned to the caller")),
        "{statements:?}"
    );
    assert!(
        statements
            .iter()
            .any(|s| s.contains("In `second`") && s.contains("only logged")),
        "{statements:?}"
    );
    assert_eq!(
        statements
            .iter()
            .filter(|s| s.contains("timeout of"))
            .count(),
        2,
        "both timeouts are kept: {statements:?}"
    );
    // The edge states a timeout only when every call site agrees; these two do not.
    let edge: Calls = serde_json::from_value(
        batch
            .edges
            .iter()
            .find(|e| e.kind == EdgeKind::Calls)
            .unwrap()
            .body
            .clone(),
    )
    .unwrap();
    assert_eq!(edge.timeout_ms, None);
    // And when they do agree, it does.
    let same = extraction(vec![
        call("first", "Charge", 10, Some(1000), Action::Returned),
        call("second", "Charge", 40, Some(1000), Action::Returned),
    ]);
    let (batch, _) = build(&fake_scan(vec![]), &same, &all_services, Timestamp(NOW));
    let edge: Calls = serde_json::from_value(
        batch
            .edges
            .iter()
            .find(|e| e.kind == EdgeKind::Calls)
            .unwrap()
            .body
            .clone(),
    )
    .unwrap();
    assert_eq!(edge.timeout_ms, Some(1000));
}

#[test]
fn methods_that_differ_only_in_punctuation_get_different_components() {
    let findings = extraction(vec![
        call("f", "GET /a/b", 10, None, Action::Returned),
        call("f", "GET /a_b", 20, None, Action::Returned),
    ]);
    let (batch, _) = build(&fake_scan(vec![]), &findings, &all_services, Timestamp(NOW));
    let ids: Vec<&str> = batch
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Component)
        .map(|n| n.id.as_str())
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
}

#[test]
fn source_text_is_redacted_in_rules_names_and_evidence_and_flagged_lines_carry_none() {
    let key = "sk-proj-FAKEFAKEFAKEFAKE1234567890";
    let mut c = call("f", "Charge", 10, Some(1000), Action::Returned);
    c.timeout.as_mut().unwrap().expr = format!("limit({key})");
    c.symbol = format!("Charge({key})");
    c.method = "Charge".into();
    let secrets = vec![SecretLocation {
        file: "src/a/main.go".into(),
        line: 11,
        end_line: 11,
        kind: "api-key",
    }];
    let (batch, _) = build(
        &fake_scan(secrets),
        &extraction(vec![c]),
        &all_services,
        Timestamp(NOW),
    );
    let dump =
        serde_json::to_string(&batch.nodes.iter().map(|n| &n.body).collect::<Vec<_>>()).unwrap();
    assert!(!dump.contains(key), "a key reached a fact: {dump}");
    // The error-handling rule cites line 11, which the secret scan flagged: no source text there.
    let evidence: Vec<String> = batch
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Evidence)
        .map(|n| {
            n.body["locator"]["symbol"]
                .as_str()
                .unwrap_or("")
                .to_owned()
        })
        .collect();
    assert!(
        evidence.iter().any(|s| s == "[REDACTED:secret]"),
        "{evidence:?}"
    );
    assert!(
        !evidence.iter().any(|s| s.contains("if err != nil")),
        "the flagged line's text must not be stored: {evidence:?}"
    );
}

#[test]
fn files_that_cannot_be_read_or_look_minified_are_skipped_and_reported_not_fatal() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/a")).unwrap();
    std::fs::write(
        root.join("src/a/ok.js"),
        "async function a() { await axios.get('/x'); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/a/latin1.js"),
        [0x66u8, 0x75, 0x6e, 0xe9, 0xff, 0xfe],
    )
    .unwrap();
    std::fs::write(
        root.join("src/a/bundle.js"),
        format!("var a = '{}';", "x".repeat(10_000)),
    )
    .unwrap();
    std::fs::write(root.join("src/a/app.min.js"), "var a=1;").unwrap();
    std::fs::create_dir_all(root.join("src/a/dist")).unwrap();
    std::fs::write(root.join("src/a/dist/out.js"), "var a=1;").unwrap();
    let got = extract_repo(root, &fake_scan(vec![])).unwrap();
    assert_eq!(got.findings.len(), 1, "only ok.js is analysed");
    let why = |f: &str| got.skipped.iter().find(|(p, _)| p == f).map(|(_, r)| *r);
    assert_eq!(why("src/a/latin1.js"), Some("not UTF-8 text"));
    assert_eq!(why("src/a/bundle.js"), Some("minified or generated"));
    assert_eq!(
        why("src/a/app.min.js"),
        None,
        "named as minified: not even considered"
    );
}

#[test]
fn a_checkout_that_became_dirty_after_the_scan_is_refused_too() {
    // A throwaway repository: editing the shared fixture would race with the other tests.
    let dir = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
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
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    std::fs::create_dir_all(dir.path().join("src/a")).unwrap();
    std::fs::write(dir.path().join("src/a/main.go"), "package main\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "one"]);
    let compose = vec![parse_compose("services:\n  a:\n    image: x\n", "compose.yaml").unwrap()];
    let s = scan(dir.path(), &compose).unwrap();
    assert!(!s.dirty);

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
    let engine = StageEngine::new(conn, graph);
    engine.create_run("run1", "p1", "j", 1).unwrap();

    // Edit a tracked file after the scan.
    std::fs::write(
        dir.path().join("src/a/main.go"),
        "package main\n// edited\n",
    )
    .unwrap();
    let result = run_code_stage(&engine, "run1", dir.path(), &s, NOW);
    assert!(
        matches!(result, Err(CodeStageError::DirtyCheckout { .. })),
        "{result:?}"
    );
    assert_eq!(
        engine.status("run1", Stage::Code).unwrap().status,
        StageStatus::Pending
    );
}
