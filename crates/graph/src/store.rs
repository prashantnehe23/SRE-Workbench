use std::collections::{BTreeMap, BTreeSet, VecDeque};

use sre_core::{Id, Status};

use crate::record::{
    Batch, Direction, EdgeKey, EdgeKind, EdgeRecord, FactKey, GraphError, Neighbour, NodeRecord,
    StoredFact, Subgraph,
};

/// Edge kinds followed from a node towards what it uses or is supported by.
const FORWARD: [EdgeKind; 4] = [
    EdgeKind::Has,
    EdgeKind::Traverses,
    EdgeKind::Calls,
    EdgeKind::SupportedBy,
];
/// Edge kinds followed backwards, to find what analyses point at a node.
const BACKWARD: [EdgeKind; 4] = [
    EdgeKind::Affects,
    EdgeKind::MeasuredAt,
    EdgeKind::Detects,
    EdgeKind::Targets,
];

/// Storage for the context graph. All implementations must pass
/// [`conformance`](crate::conformance).
///
/// Writes are upserts on natural keys (R18): the same fact written twice is stored once, and a
/// changed fact replaces the old one. An edge may only join nodes that exist.
pub trait GraphStore: Send + Sync {
    /// Write nodes then edges in one transaction: all of it, or none of it.
    fn upsert_batch(&self, batch: &Batch) -> Result<(), GraphError>;

    fn upsert_node(&self, node: &NodeRecord) -> Result<(), GraphError> {
        self.upsert_batch(&Batch {
            nodes: vec![node.clone()],
            edges: vec![],
        })
    }

    fn upsert_edge(&self, edge: &EdgeRecord) -> Result<(), GraphError> {
        self.upsert_batch(&Batch {
            nodes: vec![],
            edges: vec![edge.clone()],
        })
    }

    fn get_node(&self, id: &Id) -> Result<Option<NodeRecord>, GraphError>;

    fn get_edge(&self, key: &EdgeKey) -> Result<Option<EdgeRecord>, GraphError>;

    /// Nodes one edge away, optionally only over one edge kind. Ordered by edge kind then
    /// neighbour id.
    fn neighbours(
        &self,
        id: &Id,
        direction: Direction,
        kind: Option<EdgeKind>,
    ) -> Result<Vec<Neighbour>, GraphError>;

    /// A shortest directed path (node ids, both ends included) of at most `max_hops` edges of
    /// any kind, or `None` if there is none or either node does not exist.
    fn path(&self, from: &Id, to: &Id, max_hops: usize) -> Result<Option<Vec<Id>>, GraphError>;

    /// Set the status of a node or edge, keeping `body.envelope.status` in step.
    fn set_status(&self, key: &FactKey, status: Status) -> Result<(), GraphError>;

    /// Every node and edge with the given status, nodes first, in key order.
    fn list_by_status(&self, status: Status) -> Result<Vec<StoredFact>, GraphError>;

    /// The facts belonging to a journey: starting at the journey node, follow `HAS`,
    /// `TRAVERSES`, `CALLS` and `SUPPORTED_BY` edges forwards, and `AFFECTS`, `MEASURED_AT`,
    /// `DETECTS` and `TARGETS` edges backwards. Returns the nodes reached and the edges between
    /// them; empty if the journey does not exist.
    fn subgraph(&self, journey: &Id) -> Result<Subgraph, GraphError> {
        let Some(root) = self.get_node(journey)? else {
            return Ok(Subgraph::default());
        };
        let mut nodes: BTreeMap<Id, NodeRecord> = BTreeMap::new();
        let mut edges: BTreeMap<EdgeKey, EdgeRecord> = BTreeMap::new();
        let mut queue = VecDeque::from([root.id.clone()]);
        nodes.insert(root.id.clone(), root);
        let mut seen: BTreeSet<Id> = BTreeSet::new();
        while let Some(id) = queue.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let steps = [
                (Direction::Outgoing, FORWARD),
                (Direction::Incoming, BACKWARD),
            ];
            for (direction, kinds) in steps {
                for kind in kinds {
                    for nb in self.neighbours(&id, direction, Some(kind))? {
                        edges.insert(nb.edge.key(), nb.edge);
                        if !nodes.contains_key(&nb.node.id) {
                            queue.push_back(nb.node.id.clone());
                            nodes.insert(nb.node.id.clone(), nb.node);
                        }
                    }
                }
            }
        }
        Ok(Subgraph {
            nodes: nodes.into_values().collect(),
            edges: edges.into_values().collect(),
        })
    }
}
