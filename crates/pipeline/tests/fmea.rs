//! S6.2: FMEA generation and scoring. Rules set minimum scores where there is evidence (R3); the
//! model proposes the rest with a rationale; every failure mode cites verified evidence (R2).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use graph::{EdgeKind, EdgeRecord, FactKey, NodeKind, NodeRecord, StoredFact};
use ingest::manifest::declared;
use llm::config::ProviderId;
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use llm::structured::ValidityTally;
use pipeline::fmea::{FmeaConfig, FmeaError, FmeaRun, propose, run_fmea_stage};
use pipeline::reconcile::run_topology_stage;
use pipeline::stage::{StageEngine, StageError, StageStatus};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use pipeline::validator::{CodeSource, ValidatorError};
use rusqlite::Connection;
use serde_json::{Value, json};
use sre_core::redact::Redactor;
use sre_core::{
    CallMode, Calls, Component, ComponentKind, Confidence, CriticalityLabel, Evidence,
    EvidenceLocator, EvidenceRef, FactEnvelope, FailureMode, Has, Id, Journey, JourneyKind,
    Override, Rule, RuleKind, Score, ScoreSource, Source, Stage, Status, Timestamp, rpn,
};
use telemetry::import::import_bytes;
use telemetry::topology::derive;
use tempfile::TempDir;

const NOW: i64 = 1_764_345_600_000;
const ENTRY: &str = "web POST /buy";
const COMMIT: &str = "abc123";

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

struct FakeCode;
impl CodeSource for FakeCode {
    fn file_at(&self, _: &str, _: &str) -> Result<Option<String>, ValidatorError> {
        Ok(Some("func Handle() {\n\tclient.Call()\n}\n".to_owned()))
    }
}

struct World {
    dir: TempDir,
    engine: Arc<StageEngine>,
    journey: Id,
}

fn trace(n: u8) -> String {
    format!("{n:032x}")
}
fn sid(n: u32) -> String {
    format!("{n:016x}")
}

fn env(source: Source, evidence: &str, stage: Stage) -> FactEnvelope {
    FactEnvelope::new(
        source,
        Confidence::new(0.9).unwrap(),
        EvidenceRef::new(evidence).unwrap(),
        stage,
        Timestamp(NOW),
    )
    .with_commit(COMMIT)
}

impl World {
    fn put_node(&self, n: NodeRecord, status: Status) {
        self.engine.graph().upsert_node(&n).unwrap();
        self.engine
            .graph()
            .set_status(&FactKey::Node(n.id.clone()), status)
            .unwrap();
    }
    fn evidence(&self, name: &str) -> Id {
        let eid = id(&format!("evidence:code:{name}"));
        let e = Evidence {
            id: eid.clone(),
            locator: EvidenceLocator::Code {
                file: "src/web.go".into(),
                line_start: 1,
                line_end: 3,
                symbol: Some("Handle".into()),
            },
            envelope: env(Source::Code, eid.as_str(), Stage::Code),
        };
        self.put_node(
            NodeRecord::new(NodeKind::Evidence, &eid, &e).unwrap(),
            Status::Verified,
        );
        eid
    }
    fn component(&self, svc: &str, name: &str, kind: ComponentKind) -> (Id, Id) {
        let cid = id(&format!("component:{svc}.{name}"));
        let ev = self.evidence(&format!("{svc}.{name}"));
        let c = Component {
            id: cid.clone(),
            service_id: id(&format!("service:{svc}")),
            name: name.into(),
            kind,
            envelope: env(Source::Code, ev.as_str(), Stage::Code),
        };
        self.put_node(
            NodeRecord::new(NodeKind::Component, &cid, &c).unwrap(),
            Status::Verified,
        );
        (cid, ev)
    }
    /// A call from `component` to `service`, with an optional timeout.
    fn call(&self, component: &Id, service: &str, mode: CallMode, timeout_ms: Option<u64>) {
        let to = id(&format!("service:{service}"));
        let ev = self.evidence(&format!("call.{}.{service}", component.as_str()));
        let calls = Calls {
            from: component.clone(),
            to: to.clone(),
            protocol: "grpc".into(),
            mode,
            call_count: None,
            timeout_ms,
            retries: None,
            envelope: env(Source::Code, ev.as_str(), Stage::Code),
        };
        let e = EdgeRecord::new(EdgeKind::Calls, component, &to, &calls).unwrap();
        self.engine.graph().upsert_edge(&e).unwrap();
        self.engine
            .graph()
            .set_status(&FactKey::Edge(e.key()), Status::Verified)
            .unwrap();
    }
    fn rule(&self, component: &Id, n: u32, statement: &str) -> Id {
        let ev = self.evidence(&format!("rule.{}.{n}", component.as_str()));
        let rid = id(&format!(
            "rule:{}.{n}",
            component.as_str().trim_start_matches("component:")
        ));
        let r = Rule {
            id: rid.clone(),
            component_id: component.clone(),
            kind: RuleKind::ErrorHandling,
            statement: statement.into(),
            envelope: env(Source::Code, ev.as_str(), Stage::Code),
        };
        self.put_node(
            NodeRecord::new(NodeKind::Rule, &rid, &r).unwrap(),
            Status::Verified,
        );
        ev
    }
    fn approve_stages(&self, stages: &[&str]) {
        let c = Connection::open(self.dir.path().join("w.db")).unwrap();
        for s in stages {
            c.execute(
                "UPDATE stage_runs SET status = 'approved' WHERE run_id = 'run1' AND stage = ?1",
                [s],
            )
            .unwrap();
        }
    }
}

/// web (entry, in 4 traces) calls api (4 traces) and ads (1 trace). Journey `web POST /buy`.
/// Services web and api are critical; ads is not. Topology facts verified; journey approved.
fn world() -> World {
    let dir = TempDir::new().unwrap();
    let mut sql = open_with(
        &StoreFiles {
            db: &dir.path().join("w.db"),
            graph: None,
            backup_dir: &dir.path().join("b"),
        },
        MIGRATIONS,
        "20261128T000000Z",
    )
    .unwrap();
    sql.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('p1','demo',1)",
        [],
    )
    .unwrap();
    let span = |t: u8, i: u32, parent: Option<u32>, name: &str, kind: u8| -> Value {
        json!({"traceId": trace(t), "spanId": sid(i), "parentSpanId": parent.map(sid).unwrap_or_default(),
               "name": name, "kind": kind, "startTimeUnixNano": "1", "endTimeUnixNano": "2"})
    };
    let (mut web, mut api, mut ads) = (vec![], vec![], vec![]);
    for t in 1..=4u8 {
        let b = u32::from(t) * 100;
        web.push(span(t, b, None, "POST /buy", 2));
        web.push(span(t, b + 1, Some(b), "to api", 3));
        api.push(span(t, b + 2, Some(b + 1), "h", 2));
        if t == 1 {
            web.push(span(t, b + 5, Some(b), "to ads", 3));
            ads.push(span(t, b + 6, Some(b + 5), "h", 2));
        }
    }
    let rs = |n: &str, s: Vec<Value>| json!({"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": n}}]}, "scopeSpans": [{"spans": s}]});
    import_bytes(
        &mut sql,
        json!({"resourceSpans": [rs("web", web), rs("api", api), rs("ads", ads)]})
            .to_string()
            .as_bytes(),
        "t.json",
    )
    .unwrap();
    let graph = Arc::new(graph::sqlite::SqliteGraph::open(&dir.path().join("g.sqlite")).unwrap());
    let engine = Arc::new(StageEngine::new(
        Connection::open(dir.path().join("w.db")).unwrap(),
        graph,
    ));
    engine.create_run("run1", "p1", "journey:p1", 1).unwrap();
    let d = derive(&sql, Timestamp(NOW)).unwrap();
    run_topology_stage(
        &engine,
        "run1",
        "p1",
        &declared(&[], &[], Timestamp(NOW)),
        &d,
        NOW,
    )
    .unwrap();
    for f in engine.graph().list_by_status(Status::Proposed).unwrap() {
        let key = match f {
            StoredFact::Node(n) => FactKey::Node(n.id),
            StoredFact::Edge(e) => FactKey::Edge(e.key()),
        };
        engine.graph().set_status(&key, Status::Verified).unwrap();
    }
    let w = World {
        dir,
        engine,
        journey: id("journey:p1"),
    };
    let jev = w.evidence("journey");
    let j = Journey {
        id: w.journey.clone(),
        name: "Buy".into(),
        kind: JourneyKind::RequestResponse,
        description: "d".into(),
        business_impact: "b".into(),
        entry_point: ENTRY.into(),
        envelope: env(Source::Human, jev.as_str(), Stage::Journey),
    };
    w.put_node(
        NodeRecord::new(NodeKind::Journey, &w.journey, &j).unwrap(),
        Status::Approved,
    );
    w.approve_stages(&["journey", "topology", "code", "service_view"]);
    w
}

type Answer = Box<dyn Fn(&str, &str) -> String + Send + Sync>;

/// Answers each component with `answer(component id, the prompt)` and remembers the prompts.
struct Model {
    answer: Answer,
    asked: Mutex<Vec<String>>,
}
impl Model {
    fn new(answer: impl Fn(&str, &str) -> String + Send + Sync + 'static) -> Self {
        Self {
            answer: Box::new(answer),
            asked: Mutex::new(vec![]),
        }
    }
}
impl Provider for Model {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let user = request.user.as_str();
        self.asked.lock().unwrap().push(user.to_owned());
        let cid = user
            .split("component: ")
            .nth(1)
            .and_then(|r| r.lines().next())
            .unwrap_or("")
            .to_owned();
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&(self.answer)(&cid, user)),
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
            },
        })
    }
}

/// One failure mode, as the model writes it.
#[allow(clippy::too_many_arguments)]
fn fm(component: &str, catalogue: Option<&str>, s: u8, o: u8, d: u8, evidence: &[&str]) -> Value {
    json!({"component": component, "catalogue_id": catalogue, "name": catalogue.unwrap_or("custom thing"),
           "cause": "c", "effect": "e", "tenet": "availability",
           "severity": s, "occurrence": o, "detection": d, "rationale": "because", "evidence": evidence})
}

fn first_evidence(prompt: &str) -> String {
    prompt
        .split("evidence ids you may cite:\n- ")
        .nth(1)
        .and_then(|r| r.lines().next())
        .unwrap_or("")
        .to_owned()
}

fn run<'a>(
    w: &'a World,
    model: &'a Model,
    tally: &'a ValidityTally,
    redactor: &'a Redactor,
) -> FmeaRun<'a> {
    FmeaRun {
        engine: &w.engine,
        run_id: "run1",
        journey: &w.journey,
        provider: model,
        model: "m",
        redactor,
        code: &FakeCode,
        commit: COMMIT,
        now: NOW,
        budget_tokens: 12_000,
        tally,
        config: FmeaConfig::default(),
    }
}

fn modes(w: &World) -> Vec<(FailureMode, Status)> {
    [
        Status::Proposed,
        Status::Verified,
        Status::Approved,
        Status::Rejected,
    ]
    .into_iter()
    .flat_map(|s| w.engine.graph().list_by_status(s).unwrap())
    .filter_map(|f| match f {
        StoredFact::Node(n) if n.kind == NodeKind::FailureMode => {
            Some((serde_json::from_value(n.body).unwrap(), n.status))
        }
        _ => None,
    })
    .collect()
}

/// web calls api synchronously with no timeout, and has a handler; ads has a handler too.
fn add_components(w: &World) -> (Id, Id) {
    let (call, _) = w.component("web", "call.api.Handle", ComponentKind::SynchronousCall);
    w.call(&call, "api", CallMode::Sync, None);
    w.rule(
        &call,
        0,
        "In `handle`, an error from the Handle call is returned to the caller.",
    );
    let (handler, _) = w.component("web", "handler.Buy", ComponentKind::Compute);
    let (ads, _) = w.component("ads", "handler.Ads", ComponentKind::Compute);
    let _ = ads;
    (call, handler)
}

fn all_modes_for_everything(cid: &str, prompt: &str) -> String {
    // Every catalogue line offered, scored low, citing the first evidence offered.
    let ev = first_evidence(prompt);
    let mut out = vec![];
    for line in prompt
        .lines()
        .filter(|l| l.starts_with("- ") && l.contains(" | "))
    {
        let cat = line.trim_start_matches("- ").split(" | ").next().unwrap();
        out.push(fm(cid, Some(cat), 2, 2, 2, &[&ev]));
    }
    json!({"failure_modes": out}).to_string()
}

#[test]
fn the_bundled_configuration_is_the_default_and_is_checked() {
    assert_eq!(FmeaConfig::bundled().unwrap(), FmeaConfig::default());
    assert!(FmeaConfig::from_json("{").is_err());
    let bad = |a: u8, b: u8, c: u8| {
        FmeaConfig::from_json(&format!(
            r#"{{"severity_when_critical_and_synchronous": {a}, "occurrence_when_no_timeout": {b}, "detection_when_not_observed": {c}}}"#
        ))
        .is_err()
    };
    assert!(bad(0, 6, 8) && bad(8, 11, 8) && bad(8, 6, 0));
    assert!(!bad(8, 6, 8));
}

#[test]
fn only_components_of_critical_services_are_analysed_with_the_catalogue_offered_for_their_kind() {
    let w = world();
    add_components(&w);
    let model = Model::new(all_modes_for_everything);
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let (batch, report) = propose(&run(&w, &model, &tally, &red)).unwrap();
    // web has two components; ads (not critical) none.
    assert_eq!(report.components, 2);
    let asked = model.asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|p| !p.contains("component:ads.")));
    let call = asked
        .iter()
        .find(|p| p.contains("component:web.call.api.Handle"))
        .unwrap();
    for id in [
        "sync_call.slow",
        "sync_call.timeout",
        "sync_call.error",
        "sync_call.unavailable",
        "sync_call.wrong_response",
    ] {
        assert!(call.contains(id), "{id}");
    }
    assert!(!call.contains("queue.lost"));
    let handler = asked
        .iter()
        .find(|p| p.contains("component:web.handler.Buy"))
        .unwrap();
    assert!(handler.contains("compute.crash") && !handler.contains("sync_call."));
    assert_eq!(
        batch
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::FailureMode)
            .count(),
        7
    );
}

#[test]
fn rules_set_minimum_scores_and_the_model_cannot_go_below_them() {
    let w = world();
    let (call, _) = add_components(&w);
    // The model scores everything 2: the rules must lift severity (critical, synchronous),
    // occurrence of timeout and slow (no timeout configured), not detection (the call is in traces).
    let model = Model::new(all_modes_for_everything);
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let (batch, _) = propose(&run(&w, &model, &tally, &red)).unwrap();
    let get = |cid: &str, cat: &str| -> FailureMode {
        batch
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::FailureMode)
            .map(|n| serde_json::from_value::<FailureMode>(n.body.clone()).unwrap())
            .find(|f| f.component_id.as_str() == cid && f.catalogue_id.as_deref() == Some(cat))
            .unwrap_or_else(|| panic!("no {cid} {cat}"))
    };
    let timeout = get(call.as_str(), "sync_call.timeout");
    assert_eq!(timeout.severity.get(), 8, "critical and synchronous");
    assert_eq!(timeout.occurrence.get(), 6, "no timeout is configured");
    assert_eq!(
        timeout.detection.get(),
        2,
        "the call is seen in traces: the model's score stands"
    );
    assert_eq!(
        (
            timeout.score_sources.severity,
            timeout.score_sources.occurrence,
            timeout.score_sources.detection
        ),
        (ScoreSource::Rule, ScoreSource::Rule, ScoreSource::Model)
    );
    let error = get(call.as_str(), "sync_call.error");
    assert_eq!(
        (error.occurrence.get(), error.score_sources.occurrence),
        (2, ScoreSource::Model),
        "only timeout and slow"
    );
    assert_eq!(get(call.as_str(), "sync_call.slow").occurrence.get(), 6);
    // The written rationale says which rule did it.
    let why = timeout.rationale.unwrap();
    assert!(
        why.contains("because") && why.contains("no timeout is configured"),
        "{why}"
    );
    // A model that scores higher is not lowered.
    assert_eq!(
        rpn(timeout.severity, timeout.occurrence, timeout.detection),
        8 * 6 * 2
    );
}

#[test]
fn a_configured_timeout_lifts_nothing_and_a_model_score_above_the_minimum_stands() {
    let w = world();
    let (call, _) = w.component("web", "call.api.Timed", ComponentKind::SynchronousCall);
    w.call(&call, "api", CallMode::Sync, Some(1000));
    let model = Model::new(|cid, prompt| {
        json!({"failure_modes": [fm(cid, Some("sync_call.timeout"), 10, 3, 4, &[&first_evidence(prompt)])]}).to_string()
    });
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let (batch, _) = propose(&run(&w, &model, &tally, &red)).unwrap();
    let f: FailureMode = serde_json::from_value(
        batch
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::FailureMode)
            .unwrap()
            .body
            .clone(),
    )
    .unwrap();
    assert_eq!(
        (f.severity.get(), f.occurrence.get(), f.detection.get()),
        (10, 3, 4)
    );
    assert_eq!(f.score_sources.occurrence, ScoreSource::Model);
}

#[test]
fn no_span_on_the_path_sets_detection_to_at_least_8() {
    let w = world();
    // A call to a service the traces never show web calling.
    let ghost = {
        let gid = id("service:ghost");
        let ev = w.evidence("ghost");
        let s = sre_core::Service {
            id: gid.clone(),
            name: "ghost".into(),
            envelope: env(Source::Manifest, ev.as_str(), Stage::Topology),
        };
        w.put_node(
            NodeRecord::new(NodeKind::Service, &gid, &s).unwrap(),
            Status::Verified,
        );
        gid
    };
    let _ = ghost;
    let (call, _) = w.component("web", "call.ghost.Boo", ComponentKind::SynchronousCall);
    w.call(&call, "ghost", CallMode::Sync, Some(500));
    let model = Model::new(|cid, prompt| {
        json!({"failure_modes": [fm(cid, Some("sync_call.error"), 2, 2, 1, &[&first_evidence(prompt)])]}).to_string()
    });
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let (batch, _) = propose(&run(&w, &model, &tally, &red)).unwrap();
    let f: FailureMode = serde_json::from_value(
        batch
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::FailureMode)
            .unwrap()
            .body
            .clone(),
    )
    .unwrap();
    assert_eq!(
        (f.detection.get(), f.score_sources.detection),
        (8, ScoreSource::Rule)
    );
    assert!(f.rationale.unwrap().contains("no span"));
}

#[test]
fn a_failure_mode_must_cite_evidence_it_was_given_and_a_catalogue_entry_of_its_kind() {
    let w = world();
    let (call, _) = add_components(&w);
    let call_s = call.as_str().to_owned();
    let model = Model::new(move |cid, prompt| {
        let ev = first_evidence(prompt);
        if cid == call_s {
            json!({"failure_modes": [
                fm(cid, Some("sync_call.error"), 5, 5, 5, &[&ev]),                      // good
                fm(cid, Some("sync_call.slow"), 5, 5, 5, &["evidence:made:up"]),      // invented evidence
                fm(cid, Some("queue.lost"), 5, 5, 5, &[&ev]),                           // wrong kind
                fm(cid, None, 5, 5, 5, &[&ev]),                                          // custom: allowed
                fm("component:somewhere.else", None, 5, 5, 5, &[&ev]),                 // other component
            ]})
            .to_string()
        } else {
            json!({"failure_modes": []}).to_string()
        }
    });
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let (batch, report) = propose(&run(&w, &model, &tally, &red)).unwrap();
    assert_eq!(report.proposed, 2);
    assert_eq!(report.rejected.len(), 3, "{:?}", report.rejected);
    let names: Vec<String> = batch
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::FailureMode)
        .map(|n| n.body["catalogue_id"].to_string())
        .collect();
    assert!(
        names.contains(&"\"sync_call.error\"".to_owned()) && names.contains(&"null".to_owned())
    );
}

#[test]
fn every_failure_mode_cites_verified_evidence_and_the_model_alone_never_verifies_it() {
    let w = world();
    add_components(&w);
    let model = Model::new(all_modes_for_everything);
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let r = run(&w, &model, &tally, &red);
    let (batch, _) = propose(&r).unwrap();
    // As proposed (R2): `proposed`, `source = llm`.
    for n in batch
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::FailureMode)
    {
        assert_eq!(n.status, Status::Proposed);
        assert_eq!(n.body["envelope"]["source"], "llm");
    }
    // Run the stage: the validator checks the cited code, and only then are they verified.
    let model = Model::new(all_modes_for_everything);
    run_fmea_stage(&run(&w, &model, &tally, &red)).unwrap();
    assert_eq!(
        w.engine.status("run1", Stage::Fmea).unwrap().status,
        StageStatus::AwaitingApproval
    );
    let all = modes(&w);
    assert_eq!(all.len(), 7);
    for (f, status) in &all {
        assert_eq!(*status, Status::Verified, "{}", f.id.as_str());
        let ev = w
            .engine
            .graph()
            .get_node(&id(f.envelope.evidence_ref.as_str()))
            .unwrap()
            .unwrap();
        assert_eq!(
            (ev.kind, ev.status),
            (NodeKind::Evidence, Status::Verified),
            "{}",
            f.id.as_str()
        );
        // And it is linked to what it cites.
        let sup = w
            .engine
            .graph()
            .neighbours(
                &f.id,
                graph::Direction::Outgoing,
                Some(EdgeKind::SupportedBy),
            )
            .unwrap();
        assert!(!sup.is_empty());
        assert!(sup.iter().all(|n| n.node.status == Status::Verified));
    }
}

#[test]
fn the_stage_waits_for_the_service_view_to_be_approved() {
    let w = world();
    add_components(&w);
    w.approve_stages(&[]);
    Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .execute(
            "UPDATE stage_runs SET status = 'awaiting_approval' WHERE stage = 'service_view'",
            [],
        )
        .unwrap();
    let model = Model::new(all_modes_for_everything);
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let e = run_fmea_stage(&run(&w, &model, &tally, &red)).unwrap_err();
    assert!(
        matches!(e, FmeaError::Stage(StageError::Blocked { .. })),
        "{e}"
    );
    assert!(model.asked.lock().unwrap().is_empty());
}

#[test]
fn a_person_s_override_counts_only_once_it_is_approved() {
    let w = world();
    let (ads, _) = w.component("ads", "handler.Ads", ComponentKind::Compute);
    let _ = ads;
    let mk = |status| {
        let oid = id("override:service:ads");
        let ev = w.evidence("override");
        let o = Override {
            id: oid.clone(),
            service_id: id("service:ads"),
            label: CriticalityLabel::Critical,
            reason: "r".into(),
            computed_label: CriticalityLabel::NotCritical,
            score_at_decision: 0.35,
            actor: "A".into(),
            envelope: env(Source::Human, ev.as_str(), Stage::ServiceView),
        };
        w.put_node(
            NodeRecord::new(NodeKind::Override, &oid, &o).unwrap(),
            status,
        );
    };
    let model = Model::new(all_modes_for_everything);
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    mk(Status::Proposed);
    let (_, report) = propose(&run(&w, &model, &tally, &red)).unwrap();
    assert_eq!(report.components, 0, "a proposed override is not read (R4)");
    mk(Status::Approved);
    let (_, report) = propose(&run(&w, &model, &tally, &red)).unwrap();
    assert_eq!(report.components, 1, "an approved one is");
}

#[test]
fn re_running_creates_no_duplicates() {
    let w = world();
    add_components(&w);
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let model = Model::new(all_modes_for_everything);
    let (a, _) = propose(&run(&w, &model, &tally, &red)).unwrap();
    let (b, _) = propose(&run(&w, &model, &tally, &red)).unwrap();
    let ids = |b: &graph::Batch| -> Vec<String> {
        b.nodes.iter().map(|n| n.id.as_str().to_owned()).collect()
    };
    assert_eq!(ids(&a), ids(&b));
}

#[test]
fn an_unusable_answer_fails_the_stage_and_writes_nothing() {
    let w = world();
    add_components(&w);
    let model = Model::new(|_, _| "not json".to_owned());
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let e = run_fmea_stage(&run(&w, &model, &tally, &red)).unwrap_err();
    assert!(matches!(e, FmeaError::InvalidOutput(_)), "{e}");
    let st = w.engine.status("run1", Stage::Fmea).unwrap();
    assert_eq!(st.status, StageStatus::Failed);
    assert!(modes(&w).is_empty());
}

#[test]
fn the_cost_cap_fails_the_stage_with_that_reason() {
    struct Capped;
    impl Provider for Capped {
        fn id(&self) -> ProviderId {
            ProviderId::OpenAi
        }
        fn supports_json_schema(&self) -> bool {
            true
        }
        fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            Err(ProviderError::CostCap {
                spent: 5.0,
                cap: 5.0,
            })
        }
    }
    let w = world();
    add_components(&w);
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let model = Model::new(all_modes_for_everything);
    let mut r = run(&w, &model, &tally, &red);
    r.provider = &Capped;
    assert!(matches!(
        run_fmea_stage(&r).unwrap_err(),
        FmeaError::CostCap
    ));
    assert_eq!(
        w.engine
            .status("run1", Stage::Fmea)
            .unwrap()
            .failure_reason
            .as_deref(),
        Some("cost_cap")
    );
}

#[test]
fn what_the_model_writes_is_redacted_and_the_prompt_is_data() {
    let w = world();
    add_components(&w);
    let key = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    let k = key.to_owned();
    let model = Model::new(move |cid, prompt| {
        let mut f = fm(
            cid,
            Some("sync_call.error"),
            5,
            5,
            5,
            &[&first_evidence(prompt)],
        );
        f["cause"] = json!(format!("leaks {k}"));
        json!({"failure_modes": [f]}).to_string()
    });
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let (batch, _) = propose(&run(&w, &model, &tally, &red)).unwrap();
    assert!(
        !serde_json::to_string(
            &batch
                .nodes
                .iter()
                .map(|n| n.body.clone())
                .collect::<Vec<_>>()
        )
        .unwrap()
        .contains(key)
    );
    let prompt = model.asked.lock().unwrap()[0].clone();
    assert!(prompt.contains("<data label=\"component\">"));
    let _ = Score::new(1);
    let _ = (Has {
        from: id("a:b"),
        to: id("a:c"),
        envelope: env(Source::Code, "e", Stage::Code),
    },);
}

// ---- S6.3: a person edits the scores ----

use pipeline::fmea::{ScoreEdit, edit_scores};

fn edit(
    w: &World,
    fm_id: &str,
    e: ScoreEdit,
    actor: &str,
) -> Result<pipeline::fmea::EditedFailureMode, FmeaError> {
    edit_scores(
        &w.engine,
        "run1",
        &id(fm_id),
        &e,
        actor,
        &Redactor::standard(),
        Some(&FakeCode),
        NOW + 9,
    )
}

fn staged() -> (World, String) {
    let w = world();
    add_components(&w);
    let model = Model::new(all_modes_for_everything);
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    run_fmea_stage(&run(&w, &model, &tally, &red)).unwrap();
    let target = modes(&w)
        .into_iter()
        .find(|(f, _)| f.catalogue_id.as_deref() == Some("sync_call.timeout"))
        .unwrap()
        .0
        .id
        .as_str()
        .to_owned();
    (w, target)
}

fn scores(sev: Option<u8>, occ: Option<u8>, det: Option<u8>) -> ScoreEdit {
    ScoreEdit {
        severity: sev,
        occurrence: occ,
        detection: det,
        justification: None,
    }
}

#[test]
fn an_edit_makes_the_changed_scores_human_leaves_the_others_and_is_audited() {
    let (w, target) = staged();
    let before = modes(&w)
        .into_iter()
        .find(|(f, _)| f.id.as_str() == target)
        .unwrap()
        .0;
    let out = edit(&w, &target, scores(None, Some(9), None), "Alex Rivera").unwrap();
    let f: FailureMode = serde_json::from_value(out.node.body.clone()).unwrap();
    assert_eq!(f.occurrence.get(), 9);
    assert_eq!(f.score_sources.occurrence, ScoreSource::Human);
    assert_eq!(
        f.severity, before.severity,
        "an unedited score is unchanged"
    );
    assert_eq!(f.score_sources.severity, before.score_sources.severity);
    assert_eq!(f.score_sources.detection, before.score_sources.detection);
    assert_eq!(
        (f.envelope.source, f.envelope.confidence.get()),
        (Source::Human, 1.0)
    );
    assert!(f.rationale.unwrap().contains("Alex Rivera"));
    // The same evidence still holds, so the validator verifies it again (R2).
    assert!(out.unverified.is_none(), "{:?}", out.unverified);
    assert_eq!(out.node.status, Status::Verified);
    let n: i64 = Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE actor = 'Alex Rivera' AND action = 'edit_failure_mode_scores' AND object = ?1",
            [&target],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn a_person_may_score_below_a_rule_minimum_because_people_decide() {
    let (w, target) = staged();
    let out = edit(&w, &target, scores(Some(3), None, None), "A").unwrap();
    let f: FailureMode = serde_json::from_value(out.node.body).unwrap();
    assert_eq!(
        (f.severity.get(), f.score_sources.severity),
        (3, ScoreSource::Human)
    );
}

#[test]
fn bad_edits_are_refused_and_change_nothing() {
    let (w, target) = staged();
    let before = modes(&w)
        .into_iter()
        .find(|(f, _)| f.id.as_str() == target)
        .unwrap()
        .0;
    for (e, who) in [
        (scores(Some(0), None, None), "A"),
        (scores(None, Some(11), None), "A"),
        (scores(None, None, None), "A"),
        (scores(Some(5), None, None), " "),
    ] {
        let err = edit(&w, &target, e, who).unwrap_err();
        assert!(matches!(err, FmeaError::Invalid(_)), "{err}");
    }
    let err = edit(&w, "failure_mode:nope", scores(Some(5), None, None), "A").unwrap_err();
    assert!(matches!(err, FmeaError::NotFound(_)), "{err}");
    let after = modes(&w)
        .into_iter()
        .find(|(f, _)| f.id.as_str() == target)
        .unwrap()
        .0;
    assert_eq!(before, after);
}

#[test]
fn scores_cannot_be_edited_unless_the_stage_awaits_approval() {
    let (w, target) = staged();
    w.engine.approve("run1", Stage::Fmea, NOW + 5).unwrap();
    let err = edit(&w, &target, scores(Some(5), None, None), "A").unwrap_err();
    assert!(matches!(err, FmeaError::NotEditable(_)), "{err}");
}

#[test]
fn without_the_code_the_edited_failure_mode_stays_proposed_and_says_why() {
    let (w, target) = staged();
    let out = edit_scores(
        &w.engine,
        "run1",
        &id(&target),
        &scores(Some(5), None, None),
        "A",
        &Redactor::standard(),
        None,
        NOW + 9,
    )
    .unwrap();
    assert_eq!(out.node.status, Status::Proposed);
    assert!(out.unverified.unwrap().contains("could not be checked"));
}

#[test]
fn the_reviewer_s_name_is_redacted_in_the_fact_and_the_audit_log() {
    let (w, target) = staged();
    let key = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    let out = edit(
        &w,
        &target,
        scores(Some(5), None, None),
        &format!("me {key}"),
    )
    .unwrap();
    assert!(!out.node.body.to_string().contains(key));
    let leaked: i64 = Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE actor LIKE ?1 OR after_json LIKE ?1 OR before_json LIKE ?1",
            [format!("%{key}%")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0);
}

#[test]
fn the_audit_row_holds_the_scores_before_and_after_the_edit() {
    let (w, target) = staged();
    let before = modes(&w)
        .into_iter()
        .find(|(f, _)| f.id.as_str() == target)
        .unwrap()
        .0;
    edit(&w, &target, scores(None, Some(9), None), "Alex Rivera").unwrap();
    let (b, a): (String, String) = Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .query_row(
            "SELECT before_json, after_json FROM audit_log WHERE action = 'edit_failure_mode_scores' AND object = ?1",
            [&target],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let (b, a): (Value, Value) = (
        serde_json::from_str(&b).unwrap(),
        serde_json::from_str(&a).unwrap(),
    );
    assert_eq!(b["occurrence"], i64::from(before.occurrence.get()));
    assert_eq!(a["occurrence"], 9);
    assert_eq!(b["score_sources"]["occurrence"], "rule");
    assert_eq!(a["score_sources"]["occurrence"], "human");
}

#[test]
fn a_failure_mode_the_stage_did_not_write_cannot_be_edited() {
    let (w, _) = staged();
    // A live failure mode that is not in this stage's output (for example from another run).
    let fid = id("failure_mode:elsewhere");
    let ev = id("evidence:code:journey");
    let fm = FailureMode {
        id: fid.clone(),
        component_id: id("component:web.handler.Buy"),
        catalogue_id: None,
        name: "x".into(),
        effect: "e".into(),
        cause: "c".into(),
        tenet: sre_core::Tenet::Availability,
        severity: Score::new(5).unwrap(),
        occurrence: Score::new(5).unwrap(),
        detection: Score::new(5).unwrap(),
        score_sources: sre_core::ScoreSources {
            severity: ScoreSource::Model,
            occurrence: ScoreSource::Model,
            detection: ScoreSource::Model,
        },
        path_seen: false,
        rationale: None,
        envelope: env(Source::Llm, ev.as_str(), Stage::Fmea),
    };
    w.put_node(
        NodeRecord::new(NodeKind::FailureMode, &fid, &fm).unwrap(),
        Status::Proposed,
    );
    let err = edit(&w, fid.as_str(), scores(Some(9), None, None), "A").unwrap_err();
    assert!(matches!(err, FmeaError::NotFound(_)), "{err}");
}

// ---- S6.3b: the catastrophic watchlist and the guarded downgrade ----

/// A staged FMEA in which the model scores every failure mode severity 10.
fn staged_catastrophic() -> (World, String) {
    let w = world();
    add_components(&w);
    let model = Model::new(|cid, prompt| {
        let ev = first_evidence(prompt);
        json!({"failure_modes": [fm(cid, Some(if cid.contains("handler") { "compute.crash" } else { "sync_call.error" }), 10, 3, 3, &[&ev])]}).to_string()
    });
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    run_fmea_stage(&run(&w, &model, &tally, &red)).unwrap();
    let id = modes(&w)
        .into_iter()
        .next()
        .unwrap()
        .0
        .id
        .as_str()
        .to_owned();
    (w, id)
}

#[test]
fn lowering_a_watchlist_severity_below_9_needs_a_written_reason() {
    let (w, target) = staged_catastrophic();
    let before = modes(&w)
        .into_iter()
        .find(|(f, _)| f.id.as_str() == target)
        .unwrap()
        .0;
    assert_eq!(before.severity.get(), 10);
    // No reason, or a short one: refused, and nothing changes.
    for j in [None, Some("too short"), Some("                    ")] {
        let mut e = scores(Some(6), None, None);
        e.justification = j.map(str::to_owned);
        let err = edit(&w, &target, e, "A").unwrap_err();
        assert!(
            matches!(err, FmeaError::Invalid(ref m) if m.contains("reason")),
            "{err}"
        );
    }
    assert_eq!(
        modes(&w)
            .into_iter()
            .find(|(f, _)| f.id.as_str() == target)
            .unwrap()
            .0,
        before
    );
    // With a reason it goes through, and the reason is kept with the failure mode and in the audit.
    let mut e = scores(Some(6), None, None);
    e.justification = Some("The charge is reversible within the hour".into());
    let out = edit(&w, &target, e, "Alex Rivera").unwrap();
    let f: FailureMode = serde_json::from_value(out.node.body).unwrap();
    assert_eq!(f.severity.get(), 6);
    assert!(
        f.rationale
            .unwrap()
            .contains("The charge is reversible within the hour")
    );
    let after: String = Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .query_row(
            "SELECT after_json FROM audit_log WHERE action = 'edit_failure_mode_scores' AND object = ?1",
            [&target],
            |r| r.get(0),
        )
        .unwrap();
    assert!(after.contains("The charge is reversible within the hour"));
}

#[test]
fn a_reason_is_not_needed_to_stay_on_the_watchlist_or_for_other_items() {
    let (w, target) = staged_catastrophic();
    // 10 to 9 stays on the watchlist.
    edit(&w, &target, scores(Some(9), None, None), "A").unwrap();
    // Raising is fine, and so is any other score.
    edit(&w, &target, scores(None, Some(7), Some(7)), "A").unwrap();
    // A failure mode that was never on the watchlist can go lower freely.
    let (w2, t2) = staged();
    edit(&w2, &t2, scores(Some(2), None, None), "A").unwrap();
}

#[test]
fn a_failure_mode_remembers_whether_its_path_was_seen_in_the_traces() {
    let w = world();
    add_components(&w);
    let model = Model::new(all_modes_for_everything);
    let (tally, red) = (ValidityTally::default(), Redactor::standard());
    let (batch, _) = propose(&run(&w, &model, &tally, &red)).unwrap();
    // web's call to api is in the traces, so its failure modes were analysed with the path seen.
    for n in batch
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::FailureMode)
    {
        let f: FailureMode = serde_json::from_value(n.body.clone()).unwrap();
        assert!(f.path_seen, "{}", f.id.as_str());
    }
}

#[test]
fn the_reason_needs_15_characters_and_is_redacted() {
    let (w, target) = staged_catastrophic();
    let mut e = scores(Some(6), None, None);
    e.justification = Some("fourteen chars".into()); // 14
    assert!(matches!(
        edit(&w, &target, e.clone(), "A").unwrap_err(),
        FmeaError::Invalid(_)
    ));
    let key = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    e.justification = Some(format!("fifteen chars! {key}"));
    let out = edit(&w, &target, e, "A").unwrap();
    assert!(!out.node.body.to_string().contains(key));
    let leaked: i64 = Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE after_json LIKE ?1",
            [format!("%{key}%")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0);
    // A fact that was never on the watchlist can go from 8 to 7 with no reason.
    let (w2, t2) = staged();
    edit(&w2, &t2, scores(Some(7), None, None), "A").unwrap();
}
