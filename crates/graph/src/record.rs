//! Record types exchanged with a [`GraphStore`](crate::GraphStore).

use std::fmt;

use serde::Serialize;
use sre_core::{Fact, Id, Status};

/// Node types of the graph model (`core` types of the same name).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NodeKind {
    Journey,
    Step,
    Service,
    Component,
    ExternalDependency,
    FailureMode,
    Rule,
    Override,
    Sli,
    Slo,
    Evidence,
}

impl NodeKind {
    pub const ALL: [NodeKind; 11] = [
        Self::Journey,
        Self::Step,
        Self::Service,
        Self::Component,
        Self::ExternalDependency,
        Self::FailureMode,
        Self::Rule,
        Self::Override,
        Self::Sli,
        Self::Slo,
        Self::Evidence,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Journey => "journey",
            Self::Step => "step",
            Self::Service => "service",
            Self::Component => "component",
            Self::ExternalDependency => "external_dependency",
            Self::FailureMode => "failure_mode",
            Self::Rule => "rule",
            Self::Override => "override",
            Self::Sli => "sli",
            Self::Slo => "slo",
            Self::Evidence => "evidence",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// Edge types of the graph model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EdgeKind {
    Traverses,
    Calls,
    Has,
    Affects,
    MeasuredAt,
    Detects,
    Targets,
    SupportedBy,
}

impl EdgeKind {
    pub const ALL: [EdgeKind; 8] = [
        Self::Traverses,
        Self::Calls,
        Self::Has,
        Self::Affects,
        Self::MeasuredAt,
        Self::Detects,
        Self::Targets,
        Self::SupportedBy,
    ];

    /// The graph-model name, for example `MEASURED_AT`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Traverses => "TRAVERSES",
            Self::Calls => "CALLS",
            Self::Has => "HAS",
            Self::Affects => "AFFECTS",
            Self::MeasuredAt => "MEASURED_AT",
            Self::Detects => "DETECTS",
            Self::Targets => "TARGETS",
            Self::SupportedBy => "SUPPORTED_BY",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// A stored node: the serialized `core` node plus the fields the store indexes.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeRecord {
    pub kind: NodeKind,
    pub id: Id,
    /// Copy of `body.envelope.status`; the store keeps the two in step.
    pub status: Status,
    /// The full serialized node, including its `envelope`.
    pub body: serde_json::Value,
}

impl NodeRecord {
    pub fn new<T: Fact + Serialize>(kind: NodeKind, id: &Id, fact: &T) -> Result<Self, GraphError> {
        Ok(Self {
            kind,
            id: id.clone(),
            status: fact.envelope().status,
            body: serde_json::to_value(fact).map_err(|e| GraphError::Invalid {
                context: format!("serialize {} node {}", kind.as_str(), id.as_str()),
                message: e.to_string(),
            })?,
        })
    }
}

/// Natural key of an edge (R18).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EdgeKey {
    pub kind: EdgeKind,
    pub from: Id,
    pub to: Id,
}

impl EdgeKey {
    pub fn new(kind: EdgeKind, from: Id, to: Id) -> Self {
        Self { kind, from, to }
    }
}

impl fmt::Display for EdgeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "({})-[{}]->({})",
            self.from.as_str(),
            self.kind.as_str(),
            self.to.as_str()
        )
    }
}

/// A stored edge.
#[derive(Debug, Clone, PartialEq)]
pub struct EdgeRecord {
    pub kind: EdgeKind,
    pub from: Id,
    pub to: Id,
    pub status: Status,
    pub body: serde_json::Value,
}

impl EdgeRecord {
    pub fn new<T: Fact + Serialize>(
        kind: EdgeKind,
        from: &Id,
        to: &Id,
        fact: &T,
    ) -> Result<Self, GraphError> {
        Ok(Self {
            kind,
            from: from.clone(),
            to: to.clone(),
            status: fact.envelope().status,
            body: serde_json::to_value(fact).map_err(|e| GraphError::Invalid {
                context: format!(
                    "serialize {} edge {}->{}",
                    kind.as_str(),
                    from.as_str(),
                    to.as_str()
                ),
                message: e.to_string(),
            })?,
        })
    }

    pub fn key(&self) -> EdgeKey {
        EdgeKey::new(self.kind, self.from.clone(), self.to.clone())
    }
}

/// Identifies one node or edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FactKey {
    Node(Id),
    Edge(EdgeKey),
}

impl fmt::Display for FactKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Node(id) => write!(f, "node {}", id.as_str()),
            Self::Edge(key) => write!(f, "edge {key}"),
        }
    }
}

/// Either kind of stored fact.
#[derive(Debug, Clone, PartialEq)]
pub enum StoredFact {
    Node(NodeRecord),
    Edge(EdgeRecord),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Outgoing,
    Incoming,
}

/// A node one edge away, with the edge that leads to it.
#[derive(Debug, Clone, PartialEq)]
pub struct Neighbour {
    pub edge: EdgeRecord,
    /// The node at the far end of `edge` from the queried node.
    pub node: NodeRecord,
}

/// Facts written together in one transaction. Nodes are applied before edges, so an edge may
/// join nodes from the same batch.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Batch {
    pub nodes: Vec<NodeRecord>,
    pub edges: Vec<EdgeRecord>,
}

/// The facts belonging to one journey, in deterministic order. See
/// [`GraphStore::subgraph`](crate::GraphStore::subgraph).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Subgraph {
    pub nodes: Vec<NodeRecord>,
    pub edges: Vec<EdgeRecord>,
}

/// Errors from a graph store. Each carries the context needed to act on it.
#[derive(Debug, Clone, PartialEq)]
pub enum GraphError {
    /// The backend failed (I/O, SQL, query engine).
    Backend { context: String, message: String },
    /// An edge names a node that does not exist.
    MissingEndpoint { edge: EdgeKey, missing: Id },
    /// The node or edge to change does not exist.
    NotFound { what: String },
    /// Stored or supplied data could not be understood.
    Invalid { context: String, message: String },
}

impl GraphError {
    pub fn backend(context: impl Into<String>, err: impl fmt::Display) -> Self {
        Self::Backend {
            context: context.into(),
            message: err.to_string(),
        }
    }
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend { context, message } => write!(f, "graph store: {context}: {message}"),
            Self::MissingEndpoint { edge, missing } => {
                write!(
                    f,
                    "graph store: edge {edge} refers to missing node {}",
                    missing.as_str()
                )
            }
            Self::NotFound { what } => write!(f, "graph store: {what} not found"),
            Self::Invalid { context, message } => {
                write!(f, "graph store: invalid data ({context}): {message}")
            }
        }
    }
}

impl std::error::Error for GraphError {}
