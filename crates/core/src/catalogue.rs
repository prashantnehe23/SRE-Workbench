//! The failure-mode catalogue (S6.1): a fixed list of failure modes by component type, each mapped
//! to one reliability tenet, so analysis is consistent across services.
//!
//! The list is a data file, `data/failure-modes.tsv`, compiled in. `core` reads no files at run time
//! (R13); [`parse`] is public so a test (and a person editing the file) can see exactly what is wrong
//! with a line. The format is tab separated, one entry per line: component type, id, name, tenet,
//! description; `#` starts a comment.
//!
//! Mapping a mode to a tenet is judgement, and the choices are ours: a *timeout* is read as the
//! caller's latency target being missed (latency), an *error* or an unreachable callee as availability,
//! duplicated or reordered messages as correctness, a lost message or write as durability.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::OnceLock;

use crate::{ComponentKind, Tenet};

/// The shipped data file.
pub const BUNDLED: &str = include_str!("../data/failure-modes.tsv");

/// One failure mode of one component type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueEntry {
    /// Stable id, for example `sync_call.timeout`. Never reused.
    pub id: String,
    pub kind: ComponentKind,
    /// How it reads in a table, for example `timeout`.
    pub name: String,
    pub tenet: Tenet,
    /// What it looks like when it happens.
    pub description: String,
}

/// Why a data file was refused: the 1-based line and the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueError {
    pub line: usize,
    pub reason: String,
}

impl fmt::Display for CatalogueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "failure-mode catalogue line {}: {}",
            self.line, self.reason
        )
    }
}

impl std::error::Error for CatalogueError {}

fn kind_of(word: &str) -> Option<ComponentKind> {
    Some(match word {
        "sync_call" => ComponentKind::SynchronousCall,
        "queue" => ComponentKind::Queue,
        "datastore" => ComponentKind::Datastore,
        "compute" => ComponentKind::Compute,
        "data_pipeline" => ComponentKind::DataPipeline,
        _ => return None,
    })
}

fn tenet_of(word: &str) -> Option<Tenet> {
    Some(match word {
        "availability" => Tenet::Availability,
        "latency" => Tenet::Latency,
        "throughput" => Tenet::Throughput,
        "coverage" => Tenet::Coverage,
        "correctness" => Tenet::Correctness,
        "quality" => Tenet::Quality,
        "freshness" => Tenet::Freshness,
        "durability" => Tenet::Durability,
        _ => return None,
    })
}

/// Read a data file. Entries keep the file's order.
pub fn parse(text: &str) -> Result<Vec<CatalogueEntry>, CatalogueError> {
    let mut out = Vec::new();
    let mut ids = BTreeSet::new();
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        if raw.trim().is_empty() || raw.trim_start().starts_with('#') {
            continue;
        }
        let err = |reason: &str| CatalogueError {
            line,
            reason: reason.to_owned(),
        };
        let cols: Vec<&str> = raw.split('\t').collect();
        let [kind, id, name, tenet, description] = cols[..] else {
            return Err(err(
                "expected 5 tab-separated columns: component type, id, name, tenet, description",
            ));
        };
        let kind = kind_of(kind.trim()).ok_or_else(|| {
            err("unknown component type (sync_call, queue, datastore, compute or data_pipeline)")
        })?;
        let tenet = tenet_of(tenet.trim()).ok_or_else(|| err("unknown tenet"))?;
        let (id, name, description) = (id.trim(), name.trim(), description.trim());
        if id.is_empty() || name.is_empty() {
            return Err(err("the id and the name must not be empty"));
        }
        if description.is_empty() {
            return Err(err("the description must not be empty"));
        }
        if !ids.insert(id.to_owned()) {
            return Err(err("duplicate id"));
        }
        out.push(CatalogueEntry {
            id: id.to_owned(),
            kind,
            name: name.to_owned(),
            tenet,
            description: description.to_owned(),
        });
    }
    Ok(out)
}

/// Every failure mode, in the data file's order. If the compiled-in file were malformed this would
/// be empty; a test fails the build first (`the_bundled_data_file_parses`).
pub fn failure_modes() -> &'static [CatalogueEntry] {
    static ALL: OnceLock<Vec<CatalogueEntry>> = OnceLock::new();
    ALL.get_or_init(|| parse(BUNDLED).unwrap_or_default())
}

/// The failure modes of one component type, in the data file's order.
pub fn for_kind(kind: ComponentKind) -> impl Iterator<Item = &'static CatalogueEntry> {
    failure_modes().iter().filter(move |e| e.kind == kind)
}

/// One entry by its id.
pub fn find(id: &str) -> Option<&'static CatalogueEntry> {
    failure_modes().iter().find(|e| e.id == id)
}
