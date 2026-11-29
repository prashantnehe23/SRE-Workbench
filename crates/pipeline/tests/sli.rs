//! S7.2: SLI proposal. Boundary SLIs first, then at most three component SLIs from the top failure
//! modes (R9); each a ratio of good to valid events (R6), on the journey's menu (S7.1), measured at
//! a component in the graph and linked to failure modes that exist and are urgent (R2, R4).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use graph::{Direction, EdgeKind, FactKey, NodeKind, NodeRecord, StoredFact};
use ingest::manifest::declared;
use llm::config::ProviderId;
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use llm::structured::ValidityTally;
use pipeline::reconcile::run_topology_stage;
use pipeline::sli::{SliError, SliRun, propose, run_sli_stage};
use pipeline::stage::{StageEngine, StageError, StageStatus};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use pipeline::validator::{CodeSource, ValidatorError};
use rusqlite::Connection;
use serde_json::{Value, json};
use sre_core::redact::Redactor;
use sre_core::{
    Component, ComponentKind, Confidence, Evidence, EvidenceLocator, EvidenceRef, FactEnvelope,
    FailureMode, Id, Journey, JourneyKind, Score, ScoreSource, ScoreSources, Sli, Source, Stage,
    Status, Tenet, Timestamp,
};
use telemetry::import::import_bytes;
use telemetry::topology::derive;
use tempfile::TempDir;

const NOW: i64 = 1_764_345_600_000;
const COMMIT: &str = "abc123";
const CALL: &str = "component:web.call.api.Handle";
const HANDLER: &str = "component:web.handler.Buy";
const FM_TIMEOUT: &str = "failure_mode:web.call.api.Handle.sync_call.timeout";
const FM_CRASH: &str = "failure_mode:web.handler.Buy.compute.crash";
const FM_QUIET: &str = "failure_mode:web.call.api.Handle.sync_call.error";
const FM_PROPOSED: &str = "failure_mode:web.handler.Buy.compute.saturation";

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
    fn put(&self, n: NodeRecord, status: Status) {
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
        self.put(
            NodeRecord::new(NodeKind::Evidence, &eid, &e).unwrap(),
            Status::Verified,
        );
        eid
    }
    fn component(&self, cid: &str, kind: ComponentKind) {
        let ev = self.evidence(cid.trim_start_matches("component:"));
        let c = Component {
            id: id(cid),
            service_id: id("service:web"),
            name: cid.rsplit('.').next().unwrap().into(),
            kind,
            envelope: env(Source::Code, ev.as_str(), Stage::Code),
        };
        self.put(
            NodeRecord::new(NodeKind::Component, &c.id, &c).unwrap(),
            Status::Verified,
        );
    }
    fn failure_mode(
        &self,
        fid: &str,
        component: &str,
        cat: &str,
        sod: (u8, u8, u8),
        status: Status,
    ) {
        let ev = self.evidence(&format!("fm.{fid}"));
        let s = |n| Score::new(n).unwrap();
        let fm = FailureMode {
            id: id(fid),
            component_id: id(component),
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
        self.put(
            NodeRecord::new(NodeKind::FailureMode, &fm.id, &fm).unwrap(),
            status,
        );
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

fn trace(n: u8) -> String {
    format!("{n:032x}")
}
fn sid(n: u32) -> String {
    format!("{n:016x}")
}

fn world_of(kind: JourneyKind) -> World {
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
    let span = |t: u8, i: u32, parent: Option<u32>, name: &str, k: u8| -> Value {
        json!({"traceId": trace(t), "spanId": sid(i), "parentSpanId": parent.map(sid).unwrap_or_default(),
               "name": name, "kind": k, "startTimeUnixNano": "1", "endTimeUnixNano": "2"})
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
        kind,
        description: "d".into(),
        business_impact: "b".into(),
        entry_point: "web POST /buy".into(),
        envelope: env(Source::Human, jev.as_str(), Stage::Journey),
    };
    w.put(
        NodeRecord::new(NodeKind::Journey, &w.journey, &j).unwrap(),
        Status::Approved,
    );
    w.component(CALL, ComponentKind::SynchronousCall);
    w.component(HANDLER, ComponentKind::Compute);
    // Urgent (High) approved failure modes, a quiet (Medium) one, and one still proposed.
    w.failure_mode(
        FM_TIMEOUT,
        CALL,
        "sync_call.timeout",
        (9, 6, 5),
        Status::Approved,
    );
    w.failure_mode(
        FM_CRASH,
        HANDLER,
        "compute.crash",
        (10, 3, 3),
        Status::Approved,
    );
    w.failure_mode(
        FM_QUIET,
        CALL,
        "sync_call.error",
        (4, 3, 3),
        Status::Approved,
    );
    w.failure_mode(
        FM_PROPOSED,
        HANDLER,
        "compute.saturation",
        (10, 5, 5),
        Status::Proposed,
    );
    w.approve_stages(&["journey", "topology", "code", "service_view", "fmea"]);
    w
}

fn world() -> World {
    world_of(JourneyKind::RequestResponse)
}

/// One SLI as the model writes it.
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

fn good_answer() -> Value {
    json!({"slis": [
        sli("Buy availability", "availability", "boundary", HANDLER, &[FM_CRASH]),
        sli("Buy latency", "latency", "boundary", HANDLER, &[FM_CRASH]),
        sli("API call availability", "availability", "component", CALL, &[FM_TIMEOUT]),
    ]})
}

struct Model {
    answer: Mutex<String>,
    asked: Mutex<Vec<String>>,
}
impl Model {
    fn new(v: &Value) -> Self {
        Self {
            answer: Mutex::new(v.to_string()),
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
    fn chat(&self, r: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.asked.lock().unwrap().push(r.user.as_str().to_owned());
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&self.answer.lock().unwrap()),
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
            },
        })
    }
}

fn run<'a>(w: &'a World, m: &'a Model, tally: &'a ValidityTally, red: &'a Redactor) -> SliRun<'a> {
    SliRun {
        engine: &w.engine,
        run_id: "run1",
        journey: &w.journey,
        provider: m,
        model: "m",
        redactor: red,
        code: &FakeCode,
        commit: COMMIT,
        now: NOW,
        budget_tokens: 12_000,
        tally,
    }
}

fn slis(w: &World) -> Vec<(Sli, Status)> {
    [
        Status::Proposed,
        Status::Verified,
        Status::Approved,
        Status::Rejected,
    ]
    .into_iter()
    .flat_map(|s| w.engine.graph().list_by_status(s).unwrap())
    .filter_map(|f| match f {
        StoredFact::Node(n) if n.kind == NodeKind::Sli => {
            Some((serde_json::from_value(n.body).unwrap(), n.status))
        }
        _ => None,
    })
    .collect()
}

fn propose_with(w: &World, answer: &Value) -> (graph::Batch, pipeline::sli::SliReport) {
    let m = Model::new(answer);
    let (t, r) = (ValidityTally::default(), Redactor::standard());
    propose(&run(w, &m, &t, &r)).unwrap()
}

fn propose_err(w: &World, answer: &Value) -> SliError {
    let m = Model::new(answer);
    let (t, r) = (ValidityTally::default(), Redactor::standard());
    propose(&run(w, &m, &t, &r)).unwrap_err()
}

fn count(b: &graph::Batch) -> usize {
    b.nodes.iter().filter(|n| n.kind == NodeKind::Sli).count()
}

#[test]
fn a_good_answer_gives_boundary_slis_first_then_component_slis_linked_and_placed() {
    let w = world();
    let (batch, report) = propose_with(&w, &good_answer());
    assert_eq!((report.boundary, report.component), (2, 1));
    assert_eq!(count(&batch), 3);
    // Each SLI is measured at a component and linked to the failure modes it would reveal.
    let measured: Vec<_> = batch
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::MeasuredAt)
        .collect();
    assert_eq!(measured.len(), 3);
    assert!(
        measured
            .iter()
            .all(|e| e.to.as_str() == HANDLER || e.to.as_str() == CALL)
    );
    let detects: Vec<_> = batch
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Detects)
        .collect();
    assert_eq!(detects.len(), 3);
    assert!(detects.iter().any(|e| e.to.as_str() == FM_TIMEOUT));
    // Boundary first: the scope order in the written facts follows the proposal's order.
    let scopes: Vec<String> = batch
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Sli)
        .map(|n| n.body["scope"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(scopes, ["boundary", "boundary", "component"]);
}

#[test]
fn the_prompt_offers_the_menu_the_urgent_approved_failure_modes_and_the_components() {
    let w = world();
    let m = Model::new(&good_answer());
    let (t, r) = (ValidityTally::default(), Redactor::standard());
    propose(&run(&w, &m, &t, &r)).unwrap();
    let p = m.asked.lock().unwrap()[0].clone();
    assert!(
        p.contains("availability, latency, quality"),
        "the menu for request_response"
    );
    assert!(
        p.contains(FM_TIMEOUT) && p.contains(FM_CRASH),
        "urgent approved failure modes"
    );
    assert!(
        !p.contains(FM_QUIET),
        "a Medium one is not among the top failure modes"
    );
    assert!(
        !p.contains(FM_PROPOSED),
        "R4: a proposed failure mode is not read"
    );
    assert!(p.contains(CALL) && p.contains(HANDLER));
    assert!(p.contains("POST /buy"), "the span inventory");
    assert!(p.contains("<data label="));
}

#[test]
fn at_most_two_boundary_and_three_component_slis_are_kept_and_the_rest_reported() {
    let w = world();
    let mut all = vec![];
    for t in ["availability", "latency", "quality"] {
        all.push(sli(
            &format!("Boundary {t}"),
            t,
            "boundary",
            HANDLER,
            &[FM_CRASH],
        ));
    }
    for (t, at) in [
        ("availability", CALL),
        ("latency", CALL),
        ("quality", CALL),
        ("availability", HANDLER),
        ("latency", HANDLER),
    ] {
        all.push(sli(
            &format!("Component {t} at {at}"),
            t,
            "component",
            at,
            &[FM_TIMEOUT],
        ));
    }
    let (batch, report) = propose_with(&w, &json!({"slis": all}));
    assert_eq!((report.boundary, report.component), (2, 3));
    assert_eq!(count(&batch), 5);
    assert_eq!(report.rejected.len(), 3, "{:?}", report.rejected);
    assert!(
        report
            .rejected
            .iter()
            .any(|r| r.reason.contains("at most 2 boundary"))
    );
    assert!(
        report
            .rejected
            .iter()
            .any(|r| r.reason.contains("at most 3 component"))
    );
}

#[test]
fn a_proposal_with_no_boundary_sli_fails_the_stage() {
    let w = world();
    let e = propose_err(
        &w,
        &json!({"slis": [sli("Only component", "availability", "component", CALL, &[FM_TIMEOUT])]}),
    );
    assert!(matches!(e, SliError::NoBoundary), "{e}");
}

#[test]
fn a_tenet_outside_the_menu_for_the_journey_kind_is_rejected() {
    let w = world();
    let answer = json!({"slis": [
        sli("Buy availability", "availability", "boundary", HANDLER, &[FM_CRASH]),
        sli("Buy freshness", "freshness", "boundary", HANDLER, &[FM_CRASH]),
    ]});
    let (batch, report) = propose_with(&w, &answer);
    assert_eq!(count(&batch), 1);
    assert!(
        report.rejected[0].reason.contains("freshness")
            && report.rejected[0].reason.contains("request_response")
    );
    // The same tenet is fine on a data pipeline's menu.
    let w = world_of(JourneyKind::DataPipeline);
    let answer =
        json!({"slis": [sli("Buy freshness", "freshness", "boundary", HANDLER, &[FM_CRASH])]});
    assert_eq!(count(&propose_with(&w, &answer).0), 1);
}

#[test]
fn a_bare_percentile_or_a_latency_sli_without_its_threshold_is_rejected() {
    let w = world();
    let mut p95 = sli("Buy p95", "availability", "boundary", HANDLER, &[FM_CRASH]);
    p95["good"]["conditions"] = json!([{"field": "p95_latency_ms", "op": "lte", "value": 300}]);
    let mut no_threshold = sli("Buy latency", "latency", "boundary", HANDLER, &[FM_CRASH]);
    no_threshold["threshold"] = Value::Null;
    let keep = sli(
        "Buy availability",
        "availability",
        "boundary",
        HANDLER,
        &[FM_CRASH],
    );
    let (batch, report) = propose_with(&w, &json!({"slis": [keep, p95, no_threshold]}));
    assert_eq!(count(&batch), 1);
    let why: Vec<&str> = report.rejected.iter().map(|r| r.reason.as_str()).collect();
    assert!(why.iter().any(|w| w.contains("percentile")), "{why:?}");
    assert!(why.iter().any(|w| w.contains("threshold")), "{why:?}");
}

#[test]
fn a_good_event_definition_with_no_conditions_does_not_get_past_the_schema() {
    let w = world();
    let mut bad = sli(
        "Buy availability",
        "availability",
        "boundary",
        HANDLER,
        &[FM_CRASH],
    );
    bad["good"]["conditions"] = json!([]);
    let e = propose_err(&w, &json!({"slis": [bad]}));
    assert!(matches!(e, SliError::InvalidOutput(_)), "{e}");
}

#[test]
fn the_measurement_point_must_be_a_component_in_the_graph() {
    let w = world();
    let answer = json!({"slis": [
        sli("Good", "availability", "boundary", HANDLER, &[FM_CRASH]),
        sli("Ghost", "availability", "boundary", "component:web.nowhere", &[FM_CRASH]),
        sli("A service, not a component", "availability", "component", "service:web", &[FM_CRASH]),
    ]});
    let (batch, report) = propose_with(&w, &answer);
    assert_eq!(count(&batch), 1);
    assert_eq!(report.rejected.len(), 2);
    assert!(
        report
            .rejected
            .iter()
            .all(|r| r.reason.contains("component"))
    );
}

#[test]
fn linked_failure_modes_must_be_urgent_approved_ones_and_there_must_be_at_least_one() {
    let w = world();
    let answer = json!({"slis": [
        sli("Good", "availability", "boundary", HANDLER, &[FM_CRASH, FM_TIMEOUT]),
        sli("Links a proposed one", "availability", "boundary", HANDLER, &[FM_PROPOSED]),
        sli("Links a quiet one", "latency", "component", CALL, &[FM_QUIET]),
        sli("Links an invented one", "availability", "component", CALL, &["failure_mode:made.up"]),
    ]});
    let (batch, report) = propose_with(&w, &answer);
    assert_eq!(count(&batch), 1, "{:?}", report.rejected);
    assert_eq!(report.rejected.len(), 3);
    assert!(
        report
            .rejected
            .iter()
            .all(|r| r.reason.contains("failure mode"))
    );
    // And a failure mode list that is empty does not get past the schema.
    let mut none = sli("None", "availability", "boundary", HANDLER, &[]);
    none["failure_modes"] = json!([]);
    assert!(matches!(
        propose_err(&w, &json!({"slis": [none]})),
        SliError::InvalidOutput(_)
    ));
}

#[test]
fn the_slis_are_proposed_by_the_model_then_verified_by_the_validator_through_what_they_cite() {
    let w = world();
    let m = Model::new(&good_answer());
    let (t, r) = (ValidityTally::default(), Redactor::standard());
    let (batch, _) = propose(&run(&w, &m, &t, &r)).unwrap();
    for n in batch.nodes.iter().filter(|n| n.kind == NodeKind::Sli) {
        assert_eq!(n.status, Status::Proposed, "R2");
        assert_eq!(n.body["envelope"]["source"], "llm");
    }
    run_sli_stage(&run(&w, &m, &t, &r)).unwrap();
    assert_eq!(
        w.engine.status("run1", Stage::Sli).unwrap().status,
        StageStatus::AwaitingApproval
    );
    let all = slis(&w);
    assert_eq!(all.len(), 3);
    for (s, status) in &all {
        assert_eq!(*status, Status::Verified, "{}", s.id.as_str());
        let ev = w
            .engine
            .graph()
            .get_node(&id(s.envelope.evidence_ref.as_str()))
            .unwrap()
            .unwrap();
        assert_eq!((ev.kind, ev.status), (NodeKind::Evidence, Status::Verified));
        let links = w
            .engine
            .graph()
            .neighbours(&s.id, Direction::Outgoing, Some(EdgeKind::Detects))
            .unwrap();
        assert!(!links.is_empty());
        assert!(
            links.iter().all(|n| n.node.status == Status::Approved),
            "linked failure modes are approved ones"
        );
    }
}

#[test]
fn the_stage_waits_for_the_fmea_to_be_approved() {
    let w = world();
    Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .execute(
            "UPDATE stage_runs SET status = 'awaiting_approval' WHERE stage = 'fmea'",
            [],
        )
        .unwrap();
    let m = Model::new(&good_answer());
    let (t, r) = (ValidityTally::default(), Redactor::standard());
    let e = run_sli_stage(&run(&w, &m, &t, &r)).unwrap_err();
    assert!(
        matches!(e, SliError::Stage(StageError::Blocked { .. })),
        "{e}"
    );
    assert!(m.asked.lock().unwrap().is_empty());
}

#[test]
fn proposing_again_creates_no_duplicates_and_text_is_redacted() {
    let w = world();
    let key = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    let mut a = sli(
        "Buy availability",
        "availability",
        "boundary",
        HANDLER,
        &[FM_CRASH],
    );
    a["rationale"] = json!(format!("leaks {key}"));
    a["valid"]["description"] = json!(format!("also {key}"));
    let answer = json!({"slis": [a]});
    let (one, _) = propose_with(&w, &answer);
    let (two, _) = propose_with(&w, &answer);
    let ids = |b: &graph::Batch| {
        b.nodes
            .iter()
            .map(|n| n.id.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&one), ids(&two));
    assert!(
        !serde_json::to_string(&one.nodes.iter().map(|n| n.body.clone()).collect::<Vec<_>>())
            .unwrap()
            .contains(key)
    );
}

#[test]
fn an_unusable_answer_fails_the_stage_and_the_cost_cap_says_so() {
    let w = world();
    let m = Model::new(&json!({"nonsense": true}));
    let (t, r) = (ValidityTally::default(), Redactor::standard());
    let e = run_sli_stage(&run(&w, &m, &t, &r)).unwrap_err();
    assert!(matches!(e, SliError::InvalidOutput(_)), "{e}");
    assert_eq!(
        w.engine.status("run1", Stage::Sli).unwrap().status,
        StageStatus::Failed
    );
    assert!(slis(&w).is_empty());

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
    let mut run = run(&w, &m, &t, &r);
    run.provider = &Capped;
    assert!(matches!(
        run_sli_stage(&run).unwrap_err(),
        SliError::CostCap
    ));
    assert_eq!(
        w.engine
            .status("run1", Stage::Sli)
            .unwrap()
            .failure_reason
            .as_deref(),
        Some("cost_cap")
    );
}

// ---- S7.4: a person edits or drops an SLI ----

use pipeline::sli::{SliEdit, SliEditError, drop_sli, edit_sli};
use sre_core::{SliScope, Threshold};

/// A staged SLI stage: two boundary SLIs (availability, latency) and one component SLI.
fn staged() -> World {
    let w = world();
    let m = Model::new(&good_answer());
    let (t, r) = (ValidityTally::default(), Redactor::standard());
    run_sli_stage(&run(&w, &m, &t, &r)).unwrap();
    w
}

const WHY: &str = "The team will not use it";
const LAT: &str = "sli:boundary.web.handler.Buy.latency";
const AVAIL: &str = "sli:boundary.web.handler.Buy.availability";
const COMP: &str = "sli:component.web.call.api.Handle.availability";

fn empty_edit() -> SliEdit {
    SliEdit {
        name: None,
        scope: None,
        valid: None,
        good: None,
        threshold: None,
    }
}

fn do_edit(
    w: &World,
    id_: &str,
    e: SliEdit,
    actor: &str,
) -> Result<pipeline::sli::EditedSli, SliEditError> {
    edit_sli(
        &w.engine,
        "run1",
        &id(id_),
        &e,
        actor,
        &Redactor::standard(),
        Some(&FakeCode),
        NOW + 9,
    )
}

fn get(w: &World, id_: &str) -> (Sli, Status) {
    slis(w)
        .into_iter()
        .find(|(s, _)| s.id.as_str() == id_)
        .unwrap()
}

#[test]
fn an_edit_makes_the_sli_the_persons_own_and_a_latency_threshold_moves_its_condition() {
    let w = staged();
    let mut e = empty_edit();
    e.name = Some("Buy is quick".into());
    e.threshold = Some(Some(Threshold {
        value: 800.0,
        unit: "ms".into(),
    }));
    let out = do_edit(&w, LAT, e, "Alex Rivera").unwrap();
    let s: Sli = serde_json::from_value(out.node.body.clone()).unwrap();
    assert_eq!(s.name, "Buy is quick");
    assert_eq!(s.threshold.as_ref().unwrap().value, 800.0);
    // The good-event condition follows the threshold, so the SLI stays a ratio against it.
    sre_core::sli_menu::validate_ratio(&s).unwrap();
    assert_eq!(s.envelope.source, Source::Human);
    assert_eq!(s.envelope.confidence.get(), 1.0);
    // The same evidence still holds, so the validator verifies it again (R2).
    assert!(out.unverified.is_none(), "{:?}", out.unverified);
    assert_eq!(get(&w, LAT).1, Status::Verified);
    let n: i64 = Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE actor = 'Alex Rivera' AND action = 'edit_sli' AND object = ?1",
            [LAT],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
    // The others are untouched.
    assert_eq!(get(&w, AVAIL).0.envelope.source, Source::Llm);
}

#[test]
fn an_edit_that_would_not_be_a_ratio_or_would_break_a_limit_is_refused_and_changes_nothing() {
    let w = staged();
    let before = get(&w, LAT).0;
    // Latency without its threshold.
    let mut e = empty_edit();
    e.threshold = Some(None);
    assert!(
        matches!(do_edit(&w, LAT, e, "A").unwrap_err(), SliEditError::Invalid(m) if m.contains("threshold"))
    );
    // A percentile.
    let mut e = empty_edit();
    e.good = Some(sre_core::GoodEvents {
        description: "g".into(),
        conditions: vec![sre_core::Condition {
            field: "p95".into(),
            op: sre_core::Comparison::Lte,
            value: sre_core::ConditionValue::One(sre_core::Scalar::Number(300.0)),
        }],
    });
    assert!(
        matches!(do_edit(&w, AVAIL, e, "A").unwrap_err(), SliEditError::Invalid(m) if m.contains("percentile"))
    );
    // A blank name, a missing editor, nothing to change.
    let mut e = empty_edit();
    e.name = Some("  ".into());
    assert!(matches!(
        do_edit(&w, AVAIL, e, "A").unwrap_err(),
        SliEditError::Invalid(_)
    ));
    let mut e = empty_edit();
    e.name = Some("x".into());
    assert!(matches!(
        do_edit(&w, AVAIL, e, " ").unwrap_err(),
        SliEditError::Invalid(_)
    ));
    assert!(matches!(
        do_edit(&w, AVAIL, empty_edit(), "A").unwrap_err(),
        SliEditError::Invalid(_)
    ));
    // Two boundary SLIs already: a third scope change to boundary is over the limit (R9).
    let mut e = empty_edit();
    e.scope = Some(SliScope::Boundary);
    assert!(
        matches!(do_edit(&w, COMP, e, "A").unwrap_err(), SliEditError::Invalid(m) if m.contains("at most 2"))
    );
    assert!(matches!(
        do_edit(
            &w,
            "sli:nope",
            {
                let mut e = empty_edit();
                e.name = Some("x".into());
                e
            },
            "A"
        )
        .unwrap_err(),
        SliEditError::NotFound(_)
    ));
    assert_eq!(get(&w, LAT).0, before);
}

#[test]
fn only_while_the_stage_awaits_approval_and_the_actor_is_redacted() {
    let w = staged();
    let key = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    let mut e = empty_edit();
    e.name = Some("Renamed".into());
    let out = do_edit(&w, AVAIL, e.clone(), &format!("me {key}")).unwrap();
    assert!(!out.node.body.to_string().contains(key));
    let leaked: i64 = Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE actor LIKE ?1 OR after_json LIKE ?1",
            [format!("%{key}%")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0);
    w.engine.approve("run1", Stage::Sli, NOW + 5).unwrap();
    assert!(matches!(
        do_edit(&w, AVAIL, e, "A").unwrap_err(),
        SliEditError::NotEditable(_)
    ));
    assert!(matches!(
        drop_sli(
            &w.engine,
            "run1",
            &id(COMP),
            "A",
            WHY,
            &Redactor::standard(),
            NOW
        )
        .unwrap_err(),
        SliEditError::NotEditable(_)
    ));
}

#[test]
fn dropping_an_sli_withdraws_it_and_its_links_so_only_what_is_kept_is_approved() {
    let w = staged();
    drop_sli(
        &w.engine,
        "run1",
        &id(COMP),
        "Alex Rivera",
        WHY,
        &Redactor::standard(),
        NOW + 9,
    )
    .unwrap();
    assert_eq!(get(&w, COMP).1, Status::Rejected);
    // Its edges are gone from the live graph: no live DETECTS or MEASURED_AT from it.
    let live = w
        .engine
        .graph()
        .neighbours(&id(COMP), Direction::Outgoing, None)
        .unwrap()
        .into_iter()
        .filter(|n| n.edge.status != Status::Rejected)
        .count();
    assert_eq!(live, 0);
    let n: i64 = Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE actor = 'Alex Rivera' AND action = 'drop_sli' AND object = ?1",
            [COMP],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
    // The stage can still be approved without it, and only the kept SLIs become approved (R4).
    pipeline::gate::Gate::new(w.engine.clone())
        .decide(
            "run1",
            Stage::Sli,
            &pipeline::gate::Decision::approve("Sam", pipeline::gate::Role::Sre, None),
            NOW + 10,
        )
        .unwrap();
    assert_eq!(get(&w, COMP).1, Status::Rejected);
    assert_eq!(get(&w, AVAIL).1, Status::Approved);
    assert_eq!(get(&w, LAT).1, Status::Approved);
    // Dropping what is not there is a not-found.
    assert!(matches!(
        drop_sli(
            &w.engine,
            "run1",
            &id("sli:nope"),
            "A",
            WHY,
            &Redactor::standard(),
            NOW
        )
        .unwrap_err(),
        SliEditError::NotEditable(_) | SliEditError::NotFound(_)
    ));
}

#[test]
fn the_last_boundary_sli_cannot_be_dropped() {
    let w = staged();
    drop_sli(
        &w.engine,
        "run1",
        &id(LAT),
        "A",
        WHY,
        &Redactor::standard(),
        NOW,
    )
    .unwrap();
    let e = drop_sli(
        &w.engine,
        "run1",
        &id(AVAIL),
        "A",
        WHY,
        &Redactor::standard(),
        NOW,
    )
    .unwrap_err();
    assert!(
        matches!(e, SliEditError::Invalid(ref m) if m.contains("boundary")),
        "{e}"
    );
    assert_eq!(get(&w, AVAIL).1, Status::Verified);
}

#[test]
fn an_edit_cannot_make_the_last_boundary_sli_a_component_one() {
    let w = staged();
    // Two boundary SLIs: one may move to component scope (there are then 1 boundary and 2 component SLIs)...
    let mut e = empty_edit();
    e.scope = Some(SliScope::Component);
    do_edit(&w, LAT, e.clone(), "A").unwrap();
    // ...but the last boundary SLI stays a boundary SLI.
    let err = do_edit(&w, AVAIL, e, "A").unwrap_err();
    assert!(
        matches!(err, SliEditError::Invalid(ref m) if m.contains("boundary")),
        "{err}"
    );
    assert_eq!(get(&w, AVAIL).0.scope, SliScope::Boundary);
}

#[test]
fn only_the_slis_of_this_stage_count_towards_the_limits_and_conditions_are_redacted() {
    let w = staged();
    // An SLI of some other run is in the graph as approved: it must not count for this stage.
    let other = {
        let mut s = get(&w, AVAIL).0;
        s.id = id("sli:boundary.elsewhere.availability");
        s
    };
    w.put(
        NodeRecord::new(NodeKind::Sli, &other.id, &other).unwrap(),
        Status::Approved,
    );
    drop_sli(
        &w.engine,
        "run1",
        &id(LAT),
        "A",
        WHY,
        &Redactor::standard(),
        NOW,
    )
    .unwrap();
    let err = drop_sli(
        &w.engine,
        "run1",
        &id(AVAIL),
        "A",
        WHY,
        &Redactor::standard(),
        NOW,
    )
    .unwrap_err();
    assert!(matches!(err, SliEditError::Invalid(_)), "{err}");
    // Condition fields, text values and the unit are redacted like the descriptions.
    let key = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    let mut e = empty_edit();
    e.good = Some(sre_core::GoodEvents {
        description: "g".into(),
        conditions: vec![sre_core::Condition {
            field: "http.status_code".into(),
            op: sre_core::Comparison::Neq,
            value: sre_core::ConditionValue::One(sre_core::Scalar::Text(format!("ERR {key}"))),
        }],
    });
    let out = do_edit(&w, AVAIL, e, "A").unwrap();
    assert!(!out.node.body.to_string().contains(key));
}

#[test]
fn a_drop_needs_a_written_reason_which_is_kept_redacted_in_the_audit_log() {
    let w = staged();
    for why in ["", "  ", "too short"] {
        let e = drop_sli(
            &w.engine,
            "run1",
            &id(COMP),
            "A",
            why,
            &Redactor::standard(),
            NOW,
        )
        .unwrap_err();
        assert!(
            matches!(e, SliEditError::Invalid(ref m) if m.contains("reason")),
            "{e}"
        );
    }
    assert_eq!(get(&w, COMP).1, Status::Verified, "nothing was dropped");
    let key = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    drop_sli(
        &w.engine,
        "run1",
        &id(COMP),
        "Alex Rivera",
        &format!("We never use this one {key}"),
        &Redactor::standard(),
        NOW,
    )
    .unwrap();
    let after: String = Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .query_row(
            "SELECT after_json FROM audit_log WHERE action = 'drop_sli' AND object = ?1",
            [COMP],
            |r| r.get(0),
        )
        .unwrap();
    assert!(after.contains("We never use this one"), "{after}");
    assert!(!after.contains(key), "{after}");
}
