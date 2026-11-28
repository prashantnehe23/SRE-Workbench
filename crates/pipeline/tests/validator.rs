//! S2.9: the validator checks a fact's evidence and is the only thing that sets `verified` (R2).
//! Code evidence is checked against a real git repository, trace evidence against the span store.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use graph::{Batch, EdgeKind, EdgeRecord, FactKey, GraphStore, NodeKind, NodeRecord};
use pipeline::context::{ContextRequest, DEFAULT_BUDGET_TOKENS, build};
use pipeline::stage::StageEngine;
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use pipeline::validator::{GitSource, Validator, Verdict};
use sre_core::redact::Redactor;
use sre_core::{
    Confidence, Evidence, EvidenceLocator, EvidenceRef, FactEnvelope, Has, Id, Journey,
    JourneyKind, Service, Source, Stage, Status, Step, Timestamp, Traverses,
};
use tempfile::TempDir;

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
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

const V1: &str = "package main\n\nfunc chargeCard() error {\n\tresp, err := paymentService.Charge(ctx, req)\n\treturn err\n}\n";
const V2: &str = "package main\n\n// moved\n// moved\nfunc chargeCard() error {\n\tresp, err := paymentService.Charge(ctx, req)\n\treturn err\n}\n";

struct World {
    dir: TempDir,
    repo: PathBuf,
    commit1: String,
    commit2: String,
    engine: Arc<StageEngine>,
}

fn world() -> World {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("src/pay.go"), V1).unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let commit1 = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("src/pay.go"), V2).unwrap();
    git(&repo, &["commit", "-q", "-am", "two"]);
    let commit2 = git(&repo, &["rev-parse", "HEAD"]);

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
    World {
        dir,
        repo,
        commit1,
        commit2,
        engine,
    }
}

fn env(evidence: &str, commit: Option<&str>) -> FactEnvelope {
    let e = FactEnvelope::new(
        Source::Llm,
        Confidence::new(0.8).unwrap(),
        EvidenceRef::new(evidence).unwrap(),
        Stage::Code,
        Timestamp(1),
    );
    match commit {
        Some(c) => e.with_commit(c),
        None => e,
    }
}

impl World {
    fn graph(&self) -> &dyn GraphStore {
        self.engine.graph().as_ref()
    }

    /// A proposed service citing a proposed evidence node with `locator`.
    fn fact(&self, name: &str, locator: EvidenceLocator, commit: Option<&str>) -> FactKey {
        let ev_id = id(&format!("evidence:{name}"));
        let ev = Evidence {
            id: ev_id.clone(),
            locator,
            envelope: env(ev_id.as_str(), commit),
        };
        let svc = Service {
            id: id(&format!("service:{name}")),
            name: name.into(),
            envelope: env(ev_id.as_str(), commit),
        };
        self.graph()
            .upsert_batch(&Batch {
                nodes: vec![
                    NodeRecord::new(NodeKind::Evidence, &ev_id, &ev).unwrap(),
                    NodeRecord::new(NodeKind::Service, &svc.id, &svc).unwrap(),
                ],
                edges: vec![],
            })
            .unwrap();
        FactKey::Node(svc.id)
    }

    fn code(
        &self,
        name: &str,
        file: &str,
        a: u32,
        b: u32,
        symbol: Option<&str>,
        commit: &str,
    ) -> FactKey {
        self.fact(
            name,
            EvidenceLocator::Code {
                file: file.into(),
                line_start: a,
                line_end: b,
                symbol: symbol.map(Into::into),
            },
            Some(commit),
        )
    }

    fn validate(&self, key: &FactKey) -> Verdict {
        let git = GitSource::new(&self.repo);
        Validator::new(self.graph(), &git, self.engine.as_ref())
            .validate(key)
            .unwrap()
            .verdict
    }

    fn status(&self, key: &FactKey) -> Status {
        match key {
            FactKey::Node(i) => self.graph().get_node(i).unwrap().unwrap().status,
            FactKey::Edge(k) => self.graph().get_edge(k).unwrap().unwrap().status,
        }
    }
}

fn reason(v: Verdict) -> String {
    match v {
        Verdict::Unverified { reason } => reason,
        other => panic!("expected unverified, got {other:?}"),
    }
}

#[test]
fn code_evidence_that_holds_is_verified() {
    let w = world();
    let k = w.code(
        "ok",
        "src/pay.go",
        4,
        4,
        Some("paymentService.Charge"),
        &w.commit1,
    );
    assert_eq!(w.validate(&k), Verdict::Verified);
    assert_eq!(w.status(&k), Status::Verified);
    // The evidence node is verified with it.
    assert_eq!(
        w.status(&FactKey::Node(id("evidence:ok"))),
        Status::Verified
    );
}

#[test]
fn the_check_is_at_the_cited_commit_not_the_working_tree() {
    let w = world();
    // Line 4 holds the call at commit 1; at commit 2 (and in the working tree) it is on line 6.
    let at_one = w.code(
        "one",
        "src/pay.go",
        4,
        4,
        Some("paymentService.Charge"),
        &w.commit1,
    );
    let at_two = w.code(
        "two",
        "src/pay.go",
        4,
        4,
        Some("paymentService.Charge"),
        &w.commit2,
    );
    let at_two_right = w.code(
        "tworight",
        "src/pay.go",
        6,
        6,
        Some("paymentService.Charge"),
        &w.commit2,
    );
    assert_eq!(w.validate(&at_one), Verdict::Verified);
    assert!(reason(w.validate(&at_two)).contains("does not occur"));
    assert_eq!(w.validate(&at_two_right), Verdict::Verified);
}

#[test]
fn a_fabricated_code_citation_is_not_verified() {
    let w = world();
    let cases = [
        (
            "nofile",
            w.code("nofile", "src/ghost.go", 1, 1, Some("x"), &w.commit1),
            "does not exist",
        ),
        (
            "nocommit",
            w.code(
                "nocommit",
                "src/pay.go",
                4,
                4,
                Some("Charge"),
                "deadbeefdeadbeef",
            ),
            "does not exist",
        ),
        (
            "range",
            w.code("range", "src/pay.go", 40, 41, Some("Charge"), &w.commit1),
            "outside",
        ),
        (
            "zero",
            w.code("zero", "src/pay.go", 0, 2, Some("Charge"), &w.commit1),
            "outside",
        ),
        (
            "backwards",
            w.code("backwards", "src/pay.go", 5, 3, Some("Charge"), &w.commit1),
            "outside",
        ),
        (
            "symbol",
            w.code(
                "symbol",
                "src/pay.go",
                3,
                3,
                Some("paymentService.Charge"),
                &w.commit1,
            ),
            "does not occur",
        ),
        (
            "nosym",
            w.code("nosym", "src/pay.go", 4, 4, None, &w.commit1),
            "no symbol",
        ),
        (
            "blank",
            w.code("blank", "src/pay.go", 4, 4, Some("  "), &w.commit1),
            "no symbol",
        ),
    ];
    for (name, key, needle) in cases {
        let r = reason(w.validate(&key));
        assert!(r.contains(needle), "{name}: {r}");
        assert_eq!(w.status(&key), Status::Proposed, "{name}");
    }
    let no_commit = w.fact(
        "nocommitfield",
        EvidenceLocator::Code {
            file: "src/pay.go".into(),
            line_start: 4,
            line_end: 4,
            symbol: Some("Charge".into()),
        },
        None,
    );
    assert!(reason(w.validate(&no_commit)).contains("commit"));
}

#[test]
fn hostile_paths_and_commits_are_not_passed_to_git() {
    let w = world();
    let marker = w.dir.path().join("pwned");
    for (file, commit) in [
        ("../../etc/passwd", w.commit1.clone()),
        ("/etc/passwd", w.commit1.clone()),
        ("src/pay.go", format!("--output={}", marker.display())),
        (
            "src/pay.go",
            format!("{}; touch {}", w.commit1, marker.display()),
        ),
        ("-x", w.commit1.clone()),
        ("src/pay.go:evil", w.commit1.clone()),
    ] {
        let k = w.code(
            &format!("h{}", file.len() + commit.len()),
            file,
            1,
            1,
            Some("x"),
            &commit,
        );
        assert!(
            matches!(w.validate(&k), Verdict::Unverified { .. }),
            "{file} {commit}"
        );
    }
    assert!(
        !marker.exists(),
        "no shell is involved, and the guards are unit-tested in validator.rs"
    );
}

#[test]
fn trace_evidence_needs_the_span_to_exist() {
    let w = world();
    let c = rusqlite::Connection::open(w.dir.path().join("w.db")).unwrap();
    c.execute(
        "INSERT INTO spans (trace_id, span_id, service, name, kind, start_unix_nano, end_unix_nano) VALUES ('t1','s1','checkout','PlaceOrder','server',1,2)",
        [],
    )
    .unwrap();
    let good = w.fact(
        "tgood",
        EvidenceLocator::Trace {
            trace_id: "t1".into(),
            span_id: "s1".into(),
        },
        None,
    );
    let wrong_span = w.fact(
        "tspan",
        EvidenceLocator::Trace {
            trace_id: "t1".into(),
            span_id: "nope".into(),
        },
        None,
    );
    let wrong_trace = w.fact(
        "ttrace",
        EvidenceLocator::Trace {
            trace_id: "nope".into(),
            span_id: "s1".into(),
        },
        None,
    );
    assert_eq!(w.validate(&good), Verdict::Verified);
    assert!(reason(w.validate(&wrong_span)).contains("not in the span store"));
    assert!(reason(w.validate(&wrong_trace)).contains("not in the span store"));
    assert_eq!(w.status(&wrong_span), Status::Proposed);
}

#[test]
fn evidence_that_cannot_be_checked_stays_unverified() {
    let w = world();
    let m = w.fact(
        "man",
        EvidenceLocator::Manifest {
            file: "compose.yaml".into(),
            key: "x".into(),
        },
        None,
    );
    let d = w.fact(
        "doc",
        EvidenceLocator::Doc {
            reference: "wiki".into(),
        },
        None,
    );
    assert!(reason(w.validate(&m)).contains("cannot be verified"));
    assert!(reason(w.validate(&d)).contains("cannot be verified"));
}

#[test]
fn missing_or_wrong_evidence_references_stay_unverified() {
    let w = world();
    // A service whose evidence_ref names nothing, and one that names a non-evidence node.
    for (name, evidence_ref) in [
        ("dangling", "evidence:nothing"),
        ("notanid", "compose.yaml:1"),
        ("wrongkind", "service:wrongkind"),
    ] {
        let svc = Service {
            id: id(&format!("service:{name}")),
            name: name.into(),
            envelope: env(evidence_ref, None),
        };
        w.graph()
            .upsert_node(&NodeRecord::new(NodeKind::Service, &svc.id, &svc).unwrap())
            .unwrap();
        let key = FactKey::Node(svc.id);
        assert!(
            matches!(w.validate(&key), Verdict::Unverified { .. }),
            "{name}"
        );
        assert_eq!(w.status(&key), Status::Proposed);
    }
}

#[test]
fn only_proposed_facts_are_touched() {
    let w = world();
    let k = w.code("appr", "src/pay.go", 4, 4, Some("Charge"), &w.commit1);
    w.graph().set_status(&k, Status::Approved).unwrap();
    assert_eq!(
        w.validate(&k),
        Verdict::Skipped {
            status: Status::Approved
        }
    );
    w.graph().set_status(&k, Status::Rejected).unwrap();
    assert_eq!(
        w.validate(&k),
        Verdict::Skipped {
            status: Status::Rejected
        }
    );
    assert_eq!(
        w.status(&k),
        Status::Rejected,
        "a rejected fact is never revived by the validator"
    );
}

#[test]
fn a_fabricated_citation_does_not_appear_in_any_later_prompt() {
    let w = world();
    // A journey, one step, and two proposed services reached from it: one honest, one fabricated.
    let env_ok = |stage| {
        FactEnvelope::new(
            Source::Manifest,
            Confidence::new(1.0).unwrap(),
            EvidenceRef::new("compose.yaml:1").unwrap(),
            stage,
            Timestamp(1),
        )
    };
    let j = Journey {
        id: id("journey:checkout"),
        name: "c".into(),
        kind: JourneyKind::RequestResponse,
        description: "d".into(),
        business_impact: "b".into(),
        entry_point: "e".into(),
        envelope: env_ok(Stage::Journey),
    };
    let s = Step {
        id: id("step:pay"),
        journey_id: j.id.clone(),
        position: 1,
        name: "pay".into(),
        description: "d".into(),
        envelope: env_ok(Stage::Journey),
    };
    w.graph()
        .upsert_batch(&Batch {
            nodes: vec![
                NodeRecord::new(NodeKind::Journey, &j.id, &j).unwrap(),
                NodeRecord::new(NodeKind::Step, &s.id, &s).unwrap(),
            ],
            edges: vec![
                EdgeRecord::new(
                    EdgeKind::Has,
                    &j.id,
                    &s.id,
                    &Has {
                        from: j.id.clone(),
                        to: s.id.clone(),
                        envelope: env_ok(Stage::Journey),
                    },
                )
                .unwrap(),
            ],
        })
        .unwrap();
    for k in [FactKey::Node(j.id.clone()), FactKey::Node(s.id.clone())] {
        w.graph().set_status(&k, Status::Approved).unwrap();
    }
    let honest = w.code(
        "HONEST-SVC",
        "src/pay.go",
        4,
        4,
        Some("paymentService.Charge"),
        &w.commit1,
    );
    let fake = w.code(
        "FABRICATED-SVC",
        "src/pay.go",
        4,
        4,
        Some("thisSymbolIsInvented"),
        &w.commit1,
    );
    for name in ["HONEST-SVC", "FABRICATED-SVC"] {
        let sid = id(&format!("service:{name}"));
        let e = EdgeRecord::new(
            EdgeKind::Traverses,
            &s.id,
            &sid,
            &Traverses {
                from: s.id.clone(),
                to: sid.clone(),
                envelope: env_ok(Stage::Code),
            },
        )
        .unwrap();
        w.graph().upsert_edge(&e).unwrap();
        w.graph()
            .set_status(&FactKey::Edge(e.key()), Status::Verified)
            .unwrap();
    }
    assert_eq!(w.validate(&honest), Verdict::Verified);
    assert!(matches!(w.validate(&fake), Verdict::Unverified { .. }));

    let r = Redactor::standard();
    let ctx = build(&ContextRequest {
        graph: w.graph(),
        journey: &j.id,
        stage: Stage::Fmea,
        preamble: "x",
        inputs: &[],
        budget_tokens: DEFAULT_BUDGET_TOKENS,
        redactor: &r,
    })
    .unwrap();
    let prompt = format!("{}{}", ctx.system, ctx.user);
    assert!(
        prompt.contains("HONEST-SVC"),
        "the verified fact is in the prompt"
    );
    assert!(
        !prompt.contains("FABRICATED-SVC"),
        "the fabricated one is not"
    );
    assert!(!prompt.contains("thisSymbolIsInvented"));
}

#[test]
fn validating_a_stage_records_why_a_fact_stayed_proposed() {
    let w = world();
    let good = w.code("g", "src/pay.go", 4, 4, Some("Charge"), &w.commit1);
    let bad = w.code("b", "src/pay.go", 4, 4, Some("Nonsense"), &w.commit1);
    // Write both as the stage's output, through the engine, so the stage has a write intent.
    let (FactKey::Node(gid), FactKey::Node(bid)) = (&good, &bad) else {
        panic!()
    };
    let nodes: Vec<NodeRecord> = [gid, bid, &id("evidence:g"), &id("evidence:b")]
        .iter()
        .map(|i| w.graph().get_node(i).unwrap().unwrap())
        .collect();
    w.engine.start("run1", Stage::Code, 2).unwrap();
    w.engine
        .complete(
            "run1",
            Stage::Code,
            &Batch {
                nodes,
                edges: vec![],
            },
            3,
        )
        .unwrap();

    let git = GitSource::new(&w.repo);
    let results = w
        .engine
        .validate_stage("run1", Stage::Code, &git, 4)
        .unwrap();
    assert!(
        results
            .iter()
            .any(|v| v.fact == good && v.verdict == Verdict::Verified)
    );
    assert_eq!(w.status(&good), Status::Verified);
    assert_eq!(w.status(&bad), Status::Proposed);
    let c = rusqlite::Connection::open(w.dir.path().join("w.db")).unwrap();
    let rows: Vec<(String, String)> = {
        let mut st = c
            .prepare("SELECT object, after_json FROM audit_log WHERE action='fact_unverified'")
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(
        rows.len(),
        2,
        "the bad service and its own evidence node: {rows:?}"
    );
    assert!(rows.iter().all(|(_, after)| after.contains("Nonsense")));
    assert!(rows.iter().any(|(o, _)| o.contains("service:b")));
}

#[test]
fn only_the_validator_sets_verified() {
    // R2: model output cannot become `verified` any other way. No non-test source file outside
    // validator.rs may pass `Status::Verified` to a status write.
    fn visit(dir: &Path, hits: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                visit(&p, hits);
            } else if p.extension().is_some_and(|x| x == "rs")
                && !p.ends_with("validator.rs")
                && !p.ends_with("conformance.rs")
            {
                let text = std::fs::read_to_string(&p).unwrap();
                let code = text.split("#[cfg(test)]").next().unwrap();
                let flat: String = code.split_whitespace().collect();
                // A `set_status(` call whose arguments (up to the closing `;`) name Verified.
                let mut rest = flat.as_str();
                while let Some(i) = rest.find("set_status(") {
                    let call = &rest[i..];
                    let end = call.find(';').unwrap_or(call.len());
                    if call[..end].contains("Status::Verified") {
                        hits.push(format!("{}", p.display()));
                    }
                    rest = &call[end..];
                }
            }
        }
    }
    let mut hits = vec![];
    let crates = format!("{}/..", env!("CARGO_MANIFEST_DIR"));
    for c in std::fs::read_dir(crates).unwrap() {
        let src = c.unwrap().path().join("src");
        if src.is_dir() {
            visit(&src, &mut hits);
        }
    }
    assert!(
        hits.is_empty(),
        "Status::Verified outside the validator: {hits:?}"
    );
}

#[test]
fn rejected_evidence_cannot_verify_a_fact() {
    let w = world();
    let k = w.code(
        "rej",
        "src/pay.go",
        4,
        4,
        Some("paymentService.Charge"),
        &w.commit1,
    );
    w.graph()
        .set_status(&FactKey::Node(id("evidence:rej")), Status::Rejected)
        .unwrap();
    assert!(reason(w.validate(&k)).contains("rejected"));
    assert_eq!(w.status(&k), Status::Proposed);
}

#[test]
fn a_symlink_is_not_a_file_and_is_never_verified() {
    let w = world();
    std::os::unix::fs::symlink("src/pay.go", w.repo.join("link.go")).unwrap();
    git(&w.repo, &["add", "link.go"]);
    git(&w.repo, &["commit", "-q", "-m", "link"]);
    let c3 = git(&w.repo, &["rev-parse", "HEAD"]);
    // The link's own text is "src/pay.go": a citation of that text must not verify.
    let k = w.code("sym", "link.go", 1, 1, Some("src/pay.go"), &c3);
    assert!(reason(w.validate(&k)).contains("does not exist"));
    // A directory is not a file either.
    let d = w.code("dir", "src", 1, 1, Some("pay.go"), &c3);
    assert!(matches!(w.validate(&d), Verdict::Unverified { .. }));
}

#[test]
fn a_file_over_the_size_cap_is_not_read() {
    let w = world();
    let big = "x".repeat(5 * 1024 * 1024);
    std::fs::write(w.repo.join("big.txt"), format!("needle\n{big}\n")).unwrap();
    git(&w.repo, &["add", "big.txt"]);
    git(&w.repo, &["commit", "-q", "-m", "big"]);
    let c = git(&w.repo, &["rev-parse", "HEAD"]);
    let k = w.code("big", "big.txt", 1, 1, Some("needle"), &c);
    assert!(matches!(w.validate(&k), Verdict::Unverified { .. }));
}

#[test]
fn an_edge_fact_is_validated_like_a_node() {
    let w = world();
    let (a, b) = (id("service:ea"), id("service:eb"));
    for i in [&a, &b] {
        let s = Service {
            id: i.clone(),
            name: "n".into(),
            envelope: env("x", None),
        };
        w.graph()
            .upsert_node(&NodeRecord::new(NodeKind::Service, i, &s).unwrap())
            .unwrap();
    }
    let ev_id = id("evidence:edge");
    let ev = Evidence {
        id: ev_id.clone(),
        locator: EvidenceLocator::Code {
            file: "src/pay.go".into(),
            line_start: 4,
            line_end: 4,
            symbol: Some("paymentService.Charge".into()),
        },
        envelope: env("evidence:edge", Some(&w.commit1)),
    };
    w.graph()
        .upsert_node(&NodeRecord::new(NodeKind::Evidence, &ev_id, &ev).unwrap())
        .unwrap();
    let e = EdgeRecord::new(
        EdgeKind::Traverses,
        &a,
        &b,
        &Traverses {
            from: a.clone(),
            to: b.clone(),
            envelope: env("evidence:edge", Some(&w.commit1)),
        },
    )
    .unwrap();
    w.graph().upsert_edge(&e).unwrap();
    let key = FactKey::Edge(e.key());
    assert_eq!(w.validate(&key), Verdict::Verified);
    assert_eq!(w.status(&key), Status::Verified);
}

#[test]
fn the_last_line_of_a_file_is_inside_the_range_and_the_next_is_not() {
    let w = world();
    // V1 has 6 lines.
    let last = w.code("last", "src/pay.go", 6, 6, Some("}"), &w.commit1);
    let beyond = w.code("beyond", "src/pay.go", 6, 7, Some("}"), &w.commit1);
    // A one-character symbol is too weak to count, so use a real one on the last lines.
    assert!(
        matches!(w.validate(&last), Verdict::Unverified { .. }),
        "one character proves nothing"
    );
    let last_ok = w.code("lastok", "src/pay.go", 5, 6, Some("return err"), &w.commit1);
    assert_eq!(w.validate(&last_ok), Verdict::Verified);
    assert!(reason(w.validate(&beyond)).contains("outside"));
}
