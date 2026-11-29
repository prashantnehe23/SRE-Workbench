//! The service view (S5.1): the part of the system one journey uses.
//!
//! It is a *query*, not a copy. Which services and calls the journey uses comes from the stored
//! traces that pass the journey's entry point ([`telemetry::journey`]); what they are comes from the
//! graph. The result holds the graph's own records, so it is always current and nothing is written.
//!
//! * **R4.** Only `verified` or `approved` facts are read. A service or call the traces show but
//!   the graph does not hold in a readable state is reported (`unreadable_*`), not dropped
//!   silently and not invented.
//! * **Scope.** Services named in [`ProjectionConfig::exclude_services`] are dropped with their
//!   calls and listed in [`ServiceView::excluded`].
//! * **R3.** No model call.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use graph::{EdgeRecord, GraphError, GraphStore, NodeKind, NodeRecord, StoredFact};
use rusqlite::Connection;
use serde::Deserialize;
use telemetry::journey::{EntryPoint, JourneyError, scan};

use crate::gate::readable_facts;

const BUNDLED: &str = include_str!("../../../config/journey-scope.json");

#[derive(Debug)]
pub enum ProjectionError {
    Graph(GraphError),
    Traces(JourneyError),
    Config(String),
}

impl fmt::Display for ProjectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Graph(e) => write!(f, "projection: {e}"),
            Self::Traces(e) => write!(f, "projection: {e}"),
            Self::Config(m) => write!(f, "projection config: {m}"),
        }
    }
}

impl std::error::Error for ProjectionError {}

impl From<GraphError> for ProjectionError {
    fn from(e: GraphError) -> Self {
        Self::Graph(e)
    }
}

impl From<JourneyError> for ProjectionError {
    fn from(e: JourneyError) -> Self {
        Self::Traces(e)
    }
}

/// Which services never belong to a journey. Configuration (`config/journey-scope.json`), not code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionConfig {
    pub exclude_services: BTreeSet<String>,
}

/// The file's shape: `note` is for readers of the file and is ignored.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    #[allow(dead_code)]
    note: Option<String>,
    exclude_services: BTreeSet<String>,
}

impl Default for ProjectionConfig {
    /// The shipped defaults; a test checks they equal `config/journey-scope.json`.
    fn default() -> Self {
        Self {
            exclude_services: BTreeSet::from(["flagd".to_owned()]),
        }
    }
}

impl ProjectionConfig {
    pub fn from_json(text: &str) -> Result<Self, ProjectionError> {
        let raw: RawConfig =
            serde_json::from_str(text).map_err(|e| ProjectionError::Config(e.to_string()))?;
        let c = Self {
            exclude_services: raw.exclude_services,
        };
        if c.exclude_services.iter().any(|s| s.trim().is_empty()) {
            return Err(ProjectionError::Config(
                "exclude_services holds a blank name".into(),
            ));
        }
        Ok(c)
    }

    /// The configuration shipped in `config/journey-scope.json`.
    pub fn bundled() -> Result<Self, ProjectionError> {
        Self::from_json(BUNDLED)
    }

    pub fn load(path: &std::path::Path) -> Result<Self, ProjectionError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ProjectionError::Config(format!("{}: {e}", path.display())))?;
        Self::from_json(&text)
    }
}

/// A service on the journey: the graph's node, and how many journey traces pass through it.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewService {
    pub name: String,
    pub node: NodeRecord,
    /// Journey traces that contain this service.
    pub traces: u64,
}

/// A call between two services of the view: the graph's edge, and how many journey traces use it.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewCall {
    pub from: String,
    pub to: String,
    pub edge: EdgeRecord,
    pub traces: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServiceView {
    pub entry_point: String,
    /// Traces that pass the entry point.
    pub traces: u64,
    /// By name.
    pub services: Vec<ViewService>,
    /// By `(from, to)`.
    pub calls: Vec<ViewCall>,
    /// Services the traces reach that the configuration drops.
    pub excluded: Vec<String>,
    /// Services the traces reach with no `verified` or `approved` service node in the graph.
    pub unreadable_services: Vec<String>,
    /// Calls the traces show between non-excluded services that cannot be shown: the edge, or a
    /// service at either end, is not `verified` or `approved` in the graph.
    pub unreadable_calls: Vec<(String, String)>,
}

/// The service view of the journey that starts at `entry_point` (`"<service> <span name>"`).
pub fn project(
    graph: &dyn GraphStore,
    spans: &Connection,
    entry_point: &str,
    config: &ProjectionConfig,
) -> Result<ServiceView, ProjectionError> {
    let entry = EntryPoint::parse(entry_point)?;
    let seen = scan(spans, &entry)?;

    let mut nodes: BTreeMap<String, NodeRecord> = BTreeMap::new();
    let mut edges: BTreeMap<(String, String), EdgeRecord> = BTreeMap::new();
    for fact in readable_facts(graph)? {
        match fact {
            StoredFact::Node(n) if n.kind == NodeKind::Service => {
                if let Some(name) = n.id.as_str().strip_prefix("service:") {
                    nodes.insert(name.to_owned(), n);
                }
            }
            StoredFact::Edge(e) if e.kind == graph::EdgeKind::Calls => {
                if let (Some(f), Some(t)) = (
                    e.from.as_str().strip_prefix("service:"),
                    e.to.as_str().strip_prefix("service:"),
                ) {
                    edges.insert((f.to_owned(), t.to_owned()), e);
                }
            }
            _ => {}
        }
    }

    let mut view = ServiceView {
        entry_point: entry_point.trim().to_owned(),
        traces: seen.traces,
        ..ServiceView::default()
    };
    for (name, traces) in &seen.services {
        if config.exclude_services.contains(name) {
            view.excluded.push(name.clone());
        } else if let Some(node) = nodes.remove(name) {
            view.services.push(ViewService {
                name: name.clone(),
                node,
                traces: *traces,
            });
        } else {
            view.unreadable_services.push(name.clone());
        }
    }
    for ((from, to), traces) in &seen.calls {
        // A call to a dropped (excluded) service is out of scope; a call to a service the graph
        // does not hold readably is reported below, like the service itself.
        if config.exclude_services.contains(from) || config.exclude_services.contains(to) {
            continue;
        }
        let readable = view.services.iter().any(|s| &s.name == from)
            && view.services.iter().any(|s| &s.name == to);
        match edges
            .remove(&(from.clone(), to.clone()))
            .filter(|_| readable)
        {
            Some(edge) => view.calls.push(ViewCall {
                from: from.clone(),
                to: to.clone(),
                edge,
                traces: *traces,
            }),
            None => view.unreadable_calls.push((from.clone(), to.clone())),
        }
    }
    Ok(view)
}
