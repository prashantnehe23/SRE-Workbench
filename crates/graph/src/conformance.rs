//! Conformance suite for [`GraphStore`] (S0.3). Every implementation must pass all of it.
//!
//! Each case is a public generic function taking a path and an opener, so the same case
//! can run against any backend. Use [`conformance_suite!`] to turn the cases into tests.
//! This is test support code, so panicking assertions are intentional here.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

use sre_core::{
    Affects, CallMode, Calls, Comparison, Component, ComponentKind, Condition, ConditionValue,
    Confidence, CriticalityLabel, Detects, EventSource, Evidence, EvidenceLocator, EvidenceRef,
    FactEnvelope, FailureMode, GoodEvents, Has, Id, Journey, JourneyKind, MeasuredAt, Override,
    Rule, RuleKind, Scalar, Score, ScoreSource, ScoreSources, Service, Sli, SliScope, Slo, Source,
    Stage, Status, Step, SupportedBy, Target, Targets, Tenet, Timestamp, Traverses, ValidEvents,
};

use crate::{
    Batch, Direction, EdgeKey, EdgeKind, EdgeRecord, FactKey, GraphError, GraphStore, NodeKind,
    NodeRecord, StoredFact,
};

/// Opens (creating if needed) a store at the given file path.
pub type Open<S> = fn(&Path) -> Result<S, GraphError>;

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

fn env() -> FactEnvelope {
    FactEnvelope::new(
        Source::Manifest,
        Confidence::new(1.0).unwrap(),
        EvidenceRef::new("compose.yaml:1").unwrap(),
        Stage::Topology,
        Timestamp(1_764_345_600_000),
    )
}

pub fn svc(name: &str) -> NodeRecord {
    let s = Service {
        id: id(&format!("service:{name}")),
        name: name.into(),
        envelope: env(),
    };
    NodeRecord::new(NodeKind::Service, &s.id, &s).unwrap()
}

fn node_of(kind: NodeKind, name: &str) -> NodeRecord {
    let key = id(&format!("{}:{name}", kind.as_str()));
    match kind {
        NodeKind::Service => svc(name),
        NodeKind::Journey => {
            let j = Journey {
                id: key.clone(),
                name: name.into(),
                kind: JourneyKind::RequestResponse,
                description: String::new(),
                business_impact: String::new(),
                entry_point: String::new(),
                envelope: env(),
            };
            NodeRecord::new(kind, &key, &j).unwrap()
        }
        NodeKind::Step => {
            let s = Step {
                id: key.clone(),
                journey_id: id("journey:checkout"),
                position: 1,
                name: name.into(),
                description: String::new(),
                envelope: env(),
            };
            NodeRecord::new(kind, &key, &s).unwrap()
        }
        NodeKind::Component => {
            let c = Component {
                id: key.clone(),
                service_id: id("service:a"),
                name: name.into(),
                kind: ComponentKind::SynchronousCall,
                envelope: env(),
            };
            NodeRecord::new(kind, &key, &c).unwrap()
        }
        NodeKind::FailureMode => {
            let f = FailureMode {
                id: key.clone(),
                component_id: id("component:ca"),
                name: name.into(),
                effect: String::new(),
                cause: String::new(),
                tenet: Tenet::Latency,
                catalogue_id: None,
                severity: Score::new(8).unwrap(),
                occurrence: Score::new(5).unwrap(),
                detection: Score::new(3).unwrap(),
                score_sources: ScoreSources {
                    severity: ScoreSource::Rule,
                    occurrence: ScoreSource::Model,
                    detection: ScoreSource::Model,
                },
                path_seen: false,
                rationale: None,
                envelope: env(),
            };
            NodeRecord::new(kind, &key, &f).unwrap()
        }
        NodeKind::Sli => {
            let s = Sli {
                id: key.clone(),
                name: name.into(),
                tenet: Tenet::Availability,
                scope: SliScope::Boundary,
                valid: ValidEvents {
                    description: "v".into(),
                    source: EventSource::Span,
                    service: "svc".into(),
                    name: "op".into(),
                    filters: vec![],
                },
                good: GoodEvents {
                    description: "g".into(),
                    conditions: vec![Condition {
                        field: "status_code".into(),
                        op: Comparison::Neq,
                        value: ConditionValue::One(Scalar::Text("ERROR".into())),
                    }],
                },
                threshold: None,
                envelope: env(),
            };
            NodeRecord::new(kind, &key, &s).unwrap()
        }
        NodeKind::Slo => {
            let s = Slo {
                id: key.clone(),
                name: name.into(),
                target: Target::new(0.99).unwrap(),
                envelope: env(),
            };
            NodeRecord::new(kind, &key, &s).unwrap()
        }
        NodeKind::Evidence => {
            let e = Evidence {
                id: key.clone(),
                locator: EvidenceLocator::Doc {
                    reference: name.into(),
                },
                envelope: env(),
            };
            NodeRecord::new(kind, &key, &e).unwrap()
        }
        NodeKind::ExternalDependency => unreachable!("not used by the suite"),
        NodeKind::Override => {
            let o = Override {
                id: key.clone(),
                service_id: id("service:payment"),
                label: CriticalityLabel::Critical,
                reason: name.into(),
                computed_label: CriticalityLabel::NotCritical,
                score_at_decision: 0.35,
                actor: "Alex".into(),
                envelope: env(),
            };
            NodeRecord::new(kind, &key, &o).unwrap()
        }
        NodeKind::Rule => {
            let r = Rule {
                id: key.clone(),
                component_id: id("component:checkout.call.payment.Charge"),
                kind: RuleKind::ErrorHandling,
                statement: name.into(),
                envelope: env(),
            };
            NodeRecord::new(kind, &key, &r).unwrap()
        }
    }
}

fn n(kind: NodeKind, name: &str) -> NodeRecord {
    node_of(kind, name)
}

pub fn edge(kind: EdgeKind, from: &NodeRecord, to: &NodeRecord) -> EdgeRecord {
    let (f, t, e) = (from.id.clone(), to.id.clone(), env());
    macro_rules! simple {
        ($ty:ident) => {
            EdgeRecord::new(
                kind,
                &f,
                &t,
                &$ty {
                    from: f.clone(),
                    to: t.clone(),
                    envelope: e,
                },
            )
            .unwrap()
        };
    }
    match kind {
        EdgeKind::Traverses => simple!(Traverses),
        EdgeKind::Has => simple!(Has),
        EdgeKind::Affects => simple!(Affects),
        EdgeKind::MeasuredAt => simple!(MeasuredAt),
        EdgeKind::Detects => simple!(Detects),
        EdgeKind::Targets => simple!(Targets),
        EdgeKind::SupportedBy => simple!(SupportedBy),
        EdgeKind::Calls => EdgeRecord::new(
            kind,
            &f,
            &t,
            &Calls {
                from: f.clone(),
                to: t.clone(),
                protocol: "grpc".into(),
                mode: CallMode::Sync,
                call_count: Some(10),
                timeout_ms: None,
                retries: None,
                envelope: e,
            },
        )
        .unwrap(),
    }
}

fn put_all<S: GraphStore>(g: &S, nodes: &[&NodeRecord], edges: &[&EdgeRecord]) {
    for node in nodes {
        g.upsert_node(node).unwrap();
    }
    for e in edges {
        g.upsert_edge(e).unwrap();
    }
}

fn ids(nodes: &[NodeRecord]) -> BTreeSet<String> {
    nodes.iter().map(|n| n.id.as_str().to_owned()).collect()
}

fn names(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

pub fn upsert_node_then_get<S: GraphStore>(path: &Path, open: Open<S>) {
    let g = open(path).unwrap();
    let a = svc("a");
    assert_eq!(g.get_node(&a.id).unwrap(), None);
    g.upsert_node(&a).unwrap();
    assert_eq!(g.get_node(&a.id).unwrap(), Some(a));
}

pub fn upsert_node_is_idempotent_and_updates<S: GraphStore>(path: &Path, open: Open<S>) {
    let g = open(path).unwrap();
    let a = svc("a");
    for _ in 0..3 {
        g.upsert_node(&a).unwrap();
    }
    assert_eq!(g.list_by_status(Status::Proposed).unwrap().len(), 1);
    // Same natural key, new body: replaced, not duplicated.
    let mut changed = a.clone();
    changed.body["name"] = "renamed".into();
    g.upsert_node(&changed).unwrap();
    assert_eq!(g.list_by_status(Status::Proposed).unwrap().len(), 1);
    assert_eq!(g.get_node(&a.id).unwrap().unwrap().body["name"], "renamed");
}

pub fn upsert_edge_is_idempotent_and_needs_endpoints<S: GraphStore>(path: &Path, open: Open<S>) {
    let g = open(path).unwrap();
    let (a, b) = (svc("a"), svc("b"));
    let e = edge(EdgeKind::Calls, &a, &b);
    // Endpoints must exist.
    assert!(matches!(
        g.upsert_edge(&e),
        Err(GraphError::MissingEndpoint { .. })
    ));
    put_all(&g, &[&a, &b], &[&e]);
    g.upsert_edge(&e).unwrap();
    g.upsert_edge(&e).unwrap();
    let key = EdgeKey::new(EdgeKind::Calls, a.id.clone(), b.id.clone());
    assert_eq!(g.get_edge(&key).unwrap(), Some(e));
    let out = g.neighbours(&a.id, Direction::Outgoing, None).unwrap();
    assert_eq!(out.len(), 1, "duplicate edge created");
    // Same ends, different kind, is a different edge.
    g.upsert_edge(&edge(EdgeKind::Has, &a, &b)).unwrap();
    assert_eq!(
        g.neighbours(&a.id, Direction::Outgoing, None)
            .unwrap()
            .len(),
        2
    );
}

pub fn neighbours_by_direction_and_kind<S: GraphStore>(path: &Path, open: Open<S>) {
    let g = open(path).unwrap();
    let (a, b, c) = (svc("a"), svc("b"), svc("c"));
    put_all(
        &g,
        &[&a, &b, &c],
        &[
            &edge(EdgeKind::Calls, &a, &b),
            &edge(EdgeKind::Has, &a, &c),
            &edge(EdgeKind::Calls, &c, &b),
        ],
    );
    let out = g.neighbours(&a.id, Direction::Outgoing, None).unwrap();
    assert_eq!(
        ids(&out.iter().map(|x| x.node.clone()).collect::<Vec<_>>()),
        names(&["service:b", "service:c"])
    );
    let calls = g
        .neighbours(&a.id, Direction::Outgoing, Some(EdgeKind::Calls))
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].node.id, b.id);
    assert_eq!(calls[0].edge.kind, EdgeKind::Calls);
    let incoming = g.neighbours(&b.id, Direction::Incoming, None).unwrap();
    assert_eq!(
        ids(&incoming.iter().map(|x| x.node.clone()).collect::<Vec<_>>()),
        names(&["service:a", "service:c"])
    );
    assert!(
        g.neighbours(&a.id, Direction::Incoming, None)
            .unwrap()
            .is_empty()
    );
}

pub fn path_query_is_directed_shortest_and_bounded<S: GraphStore>(path: &Path, open: Open<S>) {
    let g = open(path).unwrap();
    let nodes: Vec<NodeRecord> = ["a", "b", "c", "d", "e", "x"]
        .iter()
        .map(|s| svc(s))
        .collect();
    let [a, b, c, d, e, x] = &nodes[..] else {
        unreachable!()
    };
    for node in &nodes {
        g.upsert_node(node).unwrap();
    }
    // a -> b -> c -> d, and a shortcut a -> e -> d. x is isolated.
    for (f, t) in [(a, b), (b, c), (c, d), (a, e), (e, d)] {
        g.upsert_edge(&edge(EdgeKind::Calls, f, t)).unwrap();
    }
    let p = |from: &NodeRecord, to: &NodeRecord, hops| {
        g.path(&from.id, &to.id, hops)
            .unwrap()
            .map(|v| v.iter().map(|i| i.as_str().to_owned()).collect::<Vec<_>>())
    };
    assert_eq!(
        p(a, d, 10),
        Some(vec![
            "service:a".into(),
            "service:e".into(),
            "service:d".into()
        ])
    );
    assert_eq!(
        p(a, c, 10),
        Some(vec![
            "service:a".into(),
            "service:b".into(),
            "service:c".into()
        ])
    );
    assert_eq!(p(a, a, 10), Some(vec!["service:a".into()]));
    assert_eq!(p(d, a, 10), None, "edges are directed");
    assert_eq!(p(a, x, 10), None, "unreachable");
    assert!(p(a, d, 2).is_some());
    assert_eq!(p(a, d, 1), None, "needs two hops");
    assert_eq!(p(a, c, 1), None);
    // Unknown node is not an error, just no path.
    assert_eq!(g.path(&id("service:nope"), &d.id, 5).unwrap(), None);
}

pub fn subgraph_for_journey_follows_the_journey_rules<S: GraphStore>(path: &Path, open: Open<S>) {
    let g = open(path).unwrap();
    let j = n(NodeKind::Journey, "checkout");
    let step = n(NodeKind::Step, "pay");
    let sa = svc("a");
    let sb = svc("b");
    let ca = n(NodeKind::Component, "ca");
    let fm = n(NodeKind::FailureMode, "timeout");
    let sli = n(NodeKind::Sli, "avail");
    let slo = n(NodeKind::Slo, "avail99");
    let ev = n(NodeKind::Evidence, "e1");
    // Unrelated to this journey.
    let j2 = n(NodeKind::Journey, "other");
    let step2 = n(NodeKind::Step, "other-step");
    let sz = svc("z");
    let cz = n(NodeKind::Component, "cz");
    let sli2 = n(NodeKind::Sli, "other-sli");
    let all = [
        &j, &step, &sa, &sb, &ca, &fm, &sli, &slo, &ev, &j2, &step2, &sz, &cz, &sli2,
    ];
    let edges = [
        edge(EdgeKind::Has, &j, &step),
        edge(EdgeKind::Traverses, &step, &sa),
        edge(EdgeKind::Calls, &sa, &sb),
        edge(EdgeKind::Has, &sa, &ca),
        edge(EdgeKind::SupportedBy, &sa, &ev),
        edge(EdgeKind::Affects, &fm, &step),
        edge(EdgeKind::Detects, &sli, &fm),
        edge(EdgeKind::MeasuredAt, &sli, &ca),
        edge(EdgeKind::Targets, &slo, &sli),
        edge(EdgeKind::Has, &j2, &step2),
        edge(EdgeKind::Traverses, &step2, &sz),
        edge(EdgeKind::Has, &sz, &cz),
        edge(EdgeKind::MeasuredAt, &sli2, &cz),
    ];
    put_all(&g, &all, &edges.iter().collect::<Vec<_>>());
    let sub = g.subgraph(&j.id).unwrap();
    assert_eq!(
        ids(&sub.nodes),
        names(&[
            "journey:checkout",
            "step:pay",
            "service:a",
            "service:b",
            "component:ca",
            "failure_mode:timeout",
            "sli:avail",
            "slo:avail99",
            "evidence:e1",
        ])
    );
    assert_eq!(
        sub.edges.len(),
        9,
        "edges among included nodes only: {:?}",
        sub.edges
            .iter()
            .map(|e| (e.kind, e.from.as_str().to_owned(), e.to.as_str().to_owned()))
            .collect::<Vec<_>>()
    );
    assert!(g.subgraph(&id("journey:missing")).unwrap().nodes.is_empty());
}

pub fn set_status_updates_record_and_envelope<S: GraphStore>(path: &Path, open: Open<S>) {
    let g = open(path).unwrap();
    let (a, b) = (svc("a"), svc("b"));
    let e = edge(EdgeKind::Calls, &a, &b);
    put_all(&g, &[&a, &b], &[&e]);
    g.set_status(&FactKey::Node(a.id.clone()), Status::Verified)
        .unwrap();
    let got = g.get_node(&a.id).unwrap().unwrap();
    assert_eq!(got.status, Status::Verified);
    assert_eq!(
        got.body["envelope"]["status"], "verified",
        "envelope in body must agree"
    );
    let ekey = EdgeKey::new(EdgeKind::Calls, a.id.clone(), b.id.clone());
    g.set_status(&FactKey::Edge(ekey.clone()), Status::Rejected)
        .unwrap();
    let got = g.get_edge(&ekey).unwrap().unwrap();
    assert_eq!(got.status, Status::Rejected);
    assert_eq!(got.body["envelope"]["status"], "rejected");
    assert!(matches!(
        g.set_status(&FactKey::Node(id("service:nope")), Status::Verified),
        Err(GraphError::NotFound { .. })
    ));
}

pub fn list_by_status_returns_nodes_and_edges<S: GraphStore>(path: &Path, open: Open<S>) {
    let g = open(path).unwrap();
    let (a, b, c) = (svc("a"), svc("b"), svc("c"));
    let e = edge(EdgeKind::Calls, &a, &b);
    put_all(&g, &[&a, &b, &c], &[&e]);
    assert_eq!(g.list_by_status(Status::Proposed).unwrap().len(), 4);
    assert!(g.list_by_status(Status::Verified).unwrap().is_empty());
    g.set_status(&FactKey::Node(b.id.clone()), Status::Verified)
        .unwrap();
    g.set_status(&FactKey::Edge(e.key()), Status::Verified)
        .unwrap();
    let verified = g.list_by_status(Status::Verified).unwrap();
    assert_eq!(verified.len(), 2);
    assert!(
        verified
            .iter()
            .any(|f| matches!(f, StoredFact::Node(nr) if nr.id == b.id))
    );
    assert!(
        verified
            .iter()
            .any(|f| matches!(f, StoredFact::Edge(er) if er.key() == e.key()))
    );
    assert_eq!(g.list_by_status(Status::Proposed).unwrap().len(), 2);
}

/// A `Rule` node (S4.2) is stored, read back unchanged, found by status and reached from its
/// component through `HAS`.
pub fn rule_nodes_round_trip_and_are_listed<S: GraphStore>(path: &Path, open: Open<S>) {
    let store = open(path).unwrap();
    let component = n(NodeKind::Component, "checkout.call.payment.Charge");
    let rule = n(NodeKind::Rule, "In chargeCard an error is returned");
    let has = edge(EdgeKind::Has, &component, &rule);
    store
        .upsert_batch(&Batch {
            nodes: vec![component.clone(), rule.clone()],
            edges: vec![has],
        })
        .unwrap();
    assert_eq!(store.get_node(&rule.id).unwrap().unwrap(), rule);
    let listed = store.list_by_status(Status::Proposed).unwrap();
    assert!(
        listed.iter().any(
            |f| matches!(f, StoredFact::Node(x) if x.kind == NodeKind::Rule && x.id == rule.id)
        )
    );
    let reached = store
        .neighbours(&component.id, Direction::Outgoing, Some(EdgeKind::Has))
        .unwrap();
    assert_eq!(reached.len(), 1);
    assert_eq!(reached[0].node.kind, NodeKind::Rule);
    // The same rule written again is one rule (R18).
    store.upsert_node(&rule).unwrap();
    let count = store
        .list_by_status(Status::Proposed)
        .unwrap()
        .iter()
        .filter(|f| matches!(f, StoredFact::Node(x) if x.kind == NodeKind::Rule))
        .count();
    assert_eq!(count, 1);
}

/// An `Override` node (S5.3) is stored, read back unchanged, found by status and reached from its
/// service through `HAS`; deciding again for the same service is one node (R18).
pub fn override_nodes_round_trip_and_are_listed<S: GraphStore>(path: &Path, open: Open<S>) {
    let store = open(path).unwrap();
    let service = n(NodeKind::Service, "payment");
    let over = n(NodeKind::Override, "Handles refunds too");
    store
        .upsert_batch(&Batch {
            nodes: vec![service.clone(), over.clone()],
            edges: vec![edge(EdgeKind::Has, &service, &over)],
        })
        .unwrap();
    assert_eq!(store.get_node(&over.id).unwrap().unwrap(), over);
    let reached = store
        .neighbours(&service.id, Direction::Outgoing, Some(EdgeKind::Has))
        .unwrap();
    assert_eq!(
        (reached.len(), reached[0].node.kind),
        (1, NodeKind::Override)
    );
    store.upsert_node(&over).unwrap();
    let count = store
        .list_by_status(Status::Proposed)
        .unwrap()
        .iter()
        .filter(|f| matches!(f, StoredFact::Node(x) if x.kind == NodeKind::Override))
        .count();
    assert_eq!(count, 1);
}

pub fn failed_batch_writes_nothing<S: GraphStore>(path: &Path, open: Open<S>) {
    let g = open(path).unwrap();
    let (a, b, ghost) = (svc("a"), svc("b"), svc("ghost"));
    let good = Batch {
        nodes: vec![a.clone(), b.clone()],
        edges: vec![edge(EdgeKind::Calls, &a, &b)],
    };
    g.upsert_batch(&good).unwrap();
    g.upsert_batch(&good).unwrap(); // idempotent
    assert_eq!(g.list_by_status(Status::Proposed).unwrap().len(), 3);
    let c = svc("c");
    let bad = Batch {
        nodes: vec![c.clone()],
        edges: vec![edge(EdgeKind::Calls, &c, &ghost)], // ghost was never created
    };
    assert!(g.upsert_batch(&bad).is_err());
    assert_eq!(g.get_node(&c.id).unwrap(), None, "partial batch was kept");
    assert_eq!(g.list_by_status(Status::Proposed).unwrap().len(), 3);
}

pub fn persists_to_a_single_file_and_reopens<S: GraphStore>(path: &Path, open: Open<S>) {
    let (a, b) = (svc("a"), svc("b"));
    let e = edge(EdgeKind::Calls, &a, &b);
    {
        let g = open(path).unwrap();
        put_all(&g, &[&a, &b], &[&e]);
        g.set_status(&FactKey::Node(a.id.clone()), Status::Approved)
            .unwrap();
    } // dropped: closed
    let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|d| d.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "expected one file after close, found {entries:?}"
    );
    let g = open(path).unwrap();
    let got = g.get_node(&a.id).unwrap().unwrap();
    assert_eq!(got.status, Status::Approved);
    assert_eq!(g.get_node(&b.id).unwrap(), Some(b.clone()));
    assert_eq!(g.get_edge(&e.key()).unwrap(), Some(e));
    // Idempotent upsert after reopen still does not duplicate.
    g.upsert_node(&b).unwrap();
    assert_eq!(g.list_by_status(Status::Proposed).unwrap().len(), 2);
}

/// Spike criterion: 5,000 nodes and 20,000 edges load in under 5 s, and a variable-length
/// path query over the result is correct (checked against an independent BFS).
pub fn loads_5000_nodes_and_20000_edges_under_5s<S: GraphStore>(path: &Path, open: Open<S>) {
    const N: usize = 5000;
    const OFFSETS: [usize; 4] = [1, 7, 31, 127];
    let g = open(path).unwrap();
    let nodes: Vec<NodeRecord> = (0..N).map(|i| svc(&format!("n{i}"))).collect();
    let mut edges = Vec::with_capacity(N * OFFSETS.len());
    let mut adj: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..N {
        for off in OFFSETS {
            let j = (i + off) % N;
            edges.push(edge(EdgeKind::Calls, &nodes[i], &nodes[j]));
            adj.entry(i).or_default().push(j);
        }
    }
    assert_eq!(edges.len(), 20_000);
    let started = Instant::now();
    g.upsert_batch(&Batch {
        nodes: nodes.clone(),
        edges,
    })
    .unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "load took {elapsed:?}");
    eprintln!("loaded 5000 nodes + 20000 edges in {elapsed:?}");

    let hops = |from: usize, to: usize| -> usize {
        let mut dist = HashMap::from([(from, 0usize)]);
        let mut q = VecDeque::from([from]);
        while let Some(u) = q.pop_front() {
            if u == to {
                return dist[&u];
            }
            for &v in &adj[&u] {
                if !dist.contains_key(&v) {
                    dist.insert(v, dist[&u] + 1);
                    q.push_back(v);
                }
            }
        }
        usize::MAX
    };
    for (from, to) in [(0usize, 3usize), (0, 127), (0, 1000), (10, 4990), (4999, 5)] {
        let want = hops(from, to);
        let got = g
            .path(&nodes[from].id, &nodes[to].id, 64)
            .unwrap()
            .unwrap_or_else(|| panic!("no path {from}->{to}"));
        assert_eq!(got.len() - 1, want, "shortest hops {from}->{to}");
    }
    assert_eq!(
        g.neighbours(&nodes[0].id, Direction::Outgoing, None)
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        g.neighbours(&nodes[0].id, Direction::Incoming, None)
            .unwrap()
            .len(),
        4
    );
}

/// Declares one `#[test]` per conformance case for a backend.
///
/// `$ext` is the file extension for the store file, `$open` a `fn(&Path) -> Result<S, GraphError>`.
#[macro_export]
macro_rules! conformance_suite {
    ($ext:literal, $open:path) => {
        $crate::conformance_suite!(@cases $ext, $open;
            upsert_node_then_get,
            upsert_node_is_idempotent_and_updates,
            upsert_edge_is_idempotent_and_needs_endpoints,
            neighbours_by_direction_and_kind,
            path_query_is_directed_shortest_and_bounded,
            subgraph_for_journey_follows_the_journey_rules,
            set_status_updates_record_and_envelope,
            list_by_status_returns_nodes_and_edges,
            failed_batch_writes_nothing,
            persists_to_a_single_file_and_reopens,
            loads_5000_nodes_and_20000_edges_under_5s,
            rule_nodes_round_trip_and_are_listed,
            override_nodes_round_trip_and_are_listed,
        );
    };
    (@cases $ext:literal, $open:path; $($case:ident),* $(,)?) => {
        $(
            #[test]
            fn $case() {
                let dir = tempfile::tempdir().unwrap();
                $crate::conformance::$case(&dir.path().join(concat!("graph.", $ext)), $open);
            }
        )*
    };
}
