//! S5.3 (pipeline half): the service view stage and a person's override of a label.
//! The score is arithmetic (S5.2) and is never changed by an override; an override is a `human`
//! fact with a reason, audited, and approved with the stage (R4).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use graph::{FactKey, GraphStore, NodeKind, StoredFact};
use ingest::manifest::declared;
use pipeline::criticality::CriticalityConfig;
use pipeline::gate::{Decision, Gate, Role, readable_facts};
use pipeline::projection::ProjectionConfig;
use pipeline::reconcile::run_topology_stage;
use pipeline::service_view::{OverrideRequest, ServiceViewError, rank, run_stage, set_override};
use pipeline::stage::{StageEngine, StageError, StageStatus};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use serde_json::{Value, json};
use sre_core::redact::Redactor;
use sre_core::{CriticalityLabel, Id, Source, Stage, Status, Timestamp};
use telemetry::import::import_bytes;
use telemetry::topology::derive;
use tempfile::TempDir;

const NOW: i64 = 1_764_345_600_000;
const ENTRY: &str = "web POST /buy";

struct World {
    dir: TempDir,
    engine: Arc<StageEngine>,
    sql: Connection,
}

fn trace(n: u8) -> String {
    format!("{n:032x}")
}
fn sid(n: u32) -> String {
    format!("{n:016x}")
}

/// web (entry) -sync-> api -sync-> db, in 4 traces; and web -sync-> ads in 1 of them.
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
    let span = |t: u8, id: u32, parent: Option<u32>, name: &str, kind: u8| -> Value {
        json!({"traceId": trace(t), "spanId": sid(id), "parentSpanId": parent.map(sid).unwrap_or_default(),
               "name": name, "kind": kind, "startTimeUnixNano": "1", "endTimeUnixNano": "2"})
    };
    let (mut web, mut api, mut db, mut ads) = (vec![], vec![], vec![], vec![]);
    for t in 1..=4u8 {
        let b = u32::from(t) * 100;
        web.push(span(t, b, None, "POST /buy", 2));
        web.push(span(t, b + 1, Some(b), "to api", 3));
        api.push(span(t, b + 2, Some(b + 1), "h", 2));
        api.push(span(t, b + 3, Some(b + 2), "to db", 3));
        db.push(span(t, b + 4, Some(b + 3), "q", 2));
        if t == 1 {
            web.push(span(t, b + 5, Some(b), "to ads", 3));
            ads.push(span(t, b + 6, Some(b + 5), "h", 2));
        }
    }
    let rs = |n: &str, s: Vec<Value>| json!({"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": n}}]}, "scopeSpans": [{"spans": s}]});
    import_bytes(
        &mut sql,
        json!({"resourceSpans": [rs("web", web), rs("api", api), rs("db", db), rs("ads", ads)]})
            .to_string()
            .as_bytes(),
        "t.json",
    )
    .unwrap();
    let graph = Arc::new(graph::sqlite::SqliteGraph::open(&dir.path().join("g.sqlite")).unwrap());
    let conn = Connection::open(dir.path().join("w.db")).unwrap();
    let engine = Arc::new(StageEngine::new(conn, graph));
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
    World { dir, engine, sql }
}

impl World {
    /// The stages before the service view have been approved (they are tested elsewhere).
    fn approve_earlier_stages(&self) {
        let c = Connection::open(self.dir.path().join("w.db")).unwrap();
        c.execute(
            "UPDATE stage_runs SET status = 'approved' WHERE run_id = 'run1' AND stage IN ('journey','topology','code')",
            [],
        )
        .unwrap();
    }
    fn ranked(&self) -> Vec<pipeline::service_view::RankedService> {
        rank(
            self.engine.graph().as_ref(),
            &self.sql,
            ENTRY,
            &ProjectionConfig::default(),
            &CriticalityConfig::default(),
        )
        .unwrap()
        .services
    }
    fn over(
        &self,
        service: &str,
        label: CriticalityLabel,
        reason: &str,
        actor: &str,
    ) -> Result<graph::NodeRecord, ServiceViewError> {
        set_override(
            &self.engine,
            "run1",
            &OverrideRequest {
                service: Id::new(format!("service:{service}")).unwrap(),
                label,
                reason: reason.into(),
                actor: actor.into(),
            },
            &Redactor::standard(),
            ENTRY,
            NOW + 1,
        )
    }
    fn status(&self) -> StageStatus {
        self.engine
            .status("run1", Stage::ServiceView)
            .unwrap()
            .status
    }
}

fn by<'a>(
    v: &'a [pipeline::service_view::RankedService],
    n: &str,
) -> &'a pipeline::service_view::RankedService {
    v.iter().find(|s| s.scored.name == n).unwrap()
}

#[test]
fn the_stage_cannot_run_until_the_code_stage_is_approved_and_then_awaits_approval() {
    let w = world();
    let e = run_stage(&w.engine, "run1", NOW).unwrap_err();
    assert!(
        matches!(e, ServiceViewError::Stage(StageError::Blocked { .. })),
        "{e}"
    );
    w.approve_earlier_stages();
    run_stage(&w.engine, "run1", NOW).unwrap();
    assert_eq!(w.status(), StageStatus::AwaitingApproval);
}

#[test]
fn without_an_override_the_label_follows_the_score() {
    let w = world();
    let r = w.ranked();
    let api = by(&r, "api");
    assert_eq!(api.label, api.computed_label);
    assert!(api.override_fact.is_none());
    assert_eq!(
        api.computed_label == CriticalityLabel::Critical,
        api.scored.critical
    );
    // ads is in 1 of 4 traces: not critical; api is in all 4: critical.
    assert_eq!(by(&r, "ads").computed_label, CriticalityLabel::NotCritical);
    assert_eq!(api.computed_label, CriticalityLabel::Critical);
}

#[test]
fn an_override_needs_the_stage_to_be_awaiting_approval() {
    let w = world();
    w.approve_earlier_stages();
    let e = w
        .over("ads", CriticalityLabel::Critical, "r", "Alex")
        .unwrap_err();
    assert!(matches!(e, ServiceViewError::NotEditable(_)), "{e}");
    run_stage(&w.engine, "run1", NOW).unwrap();
    w.over("ads", CriticalityLabel::Critical, "r", "Alex")
        .unwrap();
}

#[test]
fn an_override_changes_the_label_not_the_score_and_is_a_human_fact_with_its_reason() {
    let w = world();
    w.approve_earlier_stages();
    run_stage(&w.engine, "run1", NOW).unwrap();
    let before = by(&w.ranked(), "ads").scored.score;
    let node = w
        .over(
            "ads",
            CriticalityLabel::Critical,
            "Ads pay for the whole site",
            "Alex Rivera",
        )
        .unwrap();
    let o: sre_core::Override = serde_json::from_value(node.body.clone()).unwrap();
    assert_eq!(
        (
            o.envelope.source,
            o.envelope.status,
            o.envelope.confidence.get()
        ),
        (Source::Human, Status::Proposed, 1.0)
    );
    assert_eq!(o.envelope.stage, Stage::ServiceView);
    assert_eq!(
        (o.reason.as_str(), o.actor.as_str()),
        ("Ads pay for the whole site", "Alex Rivera")
    );
    let r = w.ranked();
    let ads = by(&r, "ads");
    assert_eq!(ads.label, CriticalityLabel::Critical);
    assert_eq!(
        ads.computed_label,
        CriticalityLabel::NotCritical,
        "what the score says is still shown"
    );
    assert_eq!(
        ads.scored.score, before,
        "the score is arithmetic and does not move"
    );
    assert!(ads.override_fact.is_some());
    // Audited with who did it.
    let n: i64 = Connection::open(w.dir.path().join("w.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE actor = 'Alex Rivera' AND action = 'override_label' AND object = 'service:ads'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn deciding_again_replaces_it_and_other_overrides_stay() {
    let w = world();
    w.approve_earlier_stages();
    run_stage(&w.engine, "run1", NOW).unwrap();
    w.over("ads", CriticalityLabel::Critical, "first", "A")
        .unwrap();
    w.over(
        "api",
        CriticalityLabel::NotCritical,
        "api is a thin proxy",
        "B",
    )
    .unwrap();
    w.over("ads", CriticalityLabel::NotCritical, "changed my mind", "A")
        .unwrap();
    let r = w.ranked();
    assert_eq!(by(&r, "ads").label, CriticalityLabel::NotCritical);
    assert_eq!(by(&r, "api").label, CriticalityLabel::NotCritical);
    let overrides = [Status::Proposed, Status::Verified, Status::Approved]
        .into_iter()
        .flat_map(|s| w.engine.graph().list_by_status(s).unwrap())
        .filter(|f| matches!(f, StoredFact::Node(n) if n.kind == NodeKind::Override))
        .count();
    assert_eq!(overrides, 2, "one per service (R18)");
    assert_eq!(w.status(), StageStatus::AwaitingApproval);
}

#[test]
fn a_reason_and_a_name_are_required_and_a_service_off_the_journey_is_refused() {
    let w = world();
    w.approve_earlier_stages();
    run_stage(&w.engine, "run1", NOW).unwrap();
    for (reason, actor) in [("", "A"), ("  ", "A"), ("r", ""), ("r", " ")] {
        let e = w
            .over("ads", CriticalityLabel::Critical, reason, actor)
            .unwrap_err();
        assert!(
            matches!(e, ServiceViewError::Invalid(_)),
            "{reason:?}/{actor:?}: {e}"
        );
    }
    let e = w
        .over("billing", CriticalityLabel::Critical, "r", "A")
        .unwrap_err();
    assert!(matches!(e, ServiceViewError::NotFound(_)), "{e}");
    assert!(w.ranked().iter().all(|s| s.override_fact.is_none()));
}

#[test]
fn what_a_person_types_is_redacted() {
    let w = world();
    w.approve_earlier_stages();
    run_stage(&w.engine, "run1", NOW).unwrap();
    let key = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    let node = w
        .over(
            "ads",
            CriticalityLabel::Critical,
            &format!("see {key}"),
            &format!("me {key}"),
        )
        .unwrap();
    assert!(!node.body.to_string().contains(key));
}

#[test]
fn approving_the_stage_approves_the_overrides_and_then_nothing_can_change() {
    let w = world();
    w.approve_earlier_stages();
    run_stage(&w.engine, "run1", NOW).unwrap();
    w.over("ads", CriticalityLabel::Critical, "r", "A").unwrap();
    // R4: a later stage reads only verified or approved facts, so the override is not read yet.
    let readable = |g: &dyn GraphStore| {
        readable_facts(g)
            .unwrap()
            .iter()
            .filter(|f| matches!(f, StoredFact::Node(n) if n.kind == NodeKind::Override))
            .count()
    };
    assert_eq!(readable(w.engine.graph().as_ref()), 0);
    let gate = Gate::new(w.engine.clone());
    gate.decide(
        "run1",
        Stage::ServiceView,
        &Decision::approve("Sam", Role::Sre, None),
        NOW + 2,
    )
    .unwrap();
    assert_eq!(readable(w.engine.graph().as_ref()), 1);
    let e = w
        .over("api", CriticalityLabel::NotCritical, "r", "A")
        .unwrap_err();
    assert!(matches!(e, ServiceViewError::NotEditable(_)), "{e}");
    assert_eq!(by(&w.ranked(), "ads").label, CriticalityLabel::Critical);
}

#[test]
fn rejecting_the_stage_withdraws_the_overrides() {
    let w = world();
    w.approve_earlier_stages();
    run_stage(&w.engine, "run1", NOW).unwrap();
    w.over("ads", CriticalityLabel::Critical, "r", "A").unwrap();
    w.engine
        .reject("run1", Stage::ServiceView, NOW + 3)
        .unwrap();
    assert!(w.ranked().iter().all(|s| s.override_fact.is_none()));
}

#[test]
fn an_override_keeps_what_the_score_said_when_it_was_decided() {
    let w = world();
    w.approve_earlier_stages();
    run_stage(&w.engine, "run1", NOW).unwrap();
    let ads = by(&w.ranked(), "ads").scored.score;
    let node = w.over("ads", CriticalityLabel::Critical, "r", "A").unwrap();
    let o: sre_core::Override = serde_json::from_value(node.body).unwrap();
    assert_eq!(o.computed_label, CriticalityLabel::NotCritical);
    assert_eq!(o.score_at_decision, ads);
}

#[test]
fn a_crash_while_adding_a_decision_loses_no_earlier_decision_and_blocks_approval_visibly() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let w = world();
    w.approve_earlier_stages();
    // A second engine on the same files that crashes when asked to.
    let armed = Arc::new(AtomicBool::new(false));
    let flag = armed.clone();
    let crashing = Arc::new(
        StageEngine::new(
            Connection::open(w.dir.path().join("w.db")).unwrap(),
            w.engine.graph().clone(),
        )
        .with_crash_hook(Arc::new(move |p| {
            p == pipeline::stage::CrashPoint::BeforeExtendWrite && flag.load(Ordering::SeqCst)
        })),
    );
    run_stage(&crashing, "run1", NOW).unwrap();
    let ask = |service: &str, label| {
        set_override(
            &crashing,
            "run1",
            &OverrideRequest {
                service: Id::new(format!("service:{service}")).unwrap(),
                label,
                reason: "r".into(),
                actor: "A".into(),
            },
            &Redactor::standard(),
            ENTRY,
            NOW + 1,
        )
    };
    ask("ads", CriticalityLabel::Critical).unwrap();
    armed.store(true, Ordering::SeqCst);
    assert!(ask("api", CriticalityLabel::NotCritical).is_err());
    // The first decision is intact and still live.
    let r = w.ranked();
    assert_eq!(by(&r, "ads").label, CriticalityLabel::Critical);
    assert!(by(&r, "ads").override_fact.is_some());
    assert!(
        by(&r, "api").override_fact.is_none(),
        "the second never got written"
    );
    // Approval refuses, visibly, rather than approving a stage that lists a fact that is not there.
    let gate = Gate::new(w.engine.clone());
    assert!(
        gate.decide(
            "run1",
            Stage::ServiceView,
            &Decision::approve("Sam", Role::Sre, None),
            NOW + 2
        )
        .is_err()
    );
    // Deciding again (no crash) repairs it, and the earlier decision is still there.
    armed.store(false, Ordering::SeqCst);
    ask("api", CriticalityLabel::NotCritical).unwrap();
    gate.decide(
        "run1",
        Stage::ServiceView,
        &Decision::approve("Sam", Role::Sre, None),
        NOW + 3,
    )
    .unwrap();
    assert_eq!(by(&w.ranked(), "ads").label, CriticalityLabel::Critical);
}
