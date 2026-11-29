//! The instrumentation plan (S7.3): for each SLI, whether the spans in the store can compute it, and
//! if not what to add and where.
//!
//! Worked out from the store, not by a model (R3), so every "existing" claim is true by
//! construction: a span name is listed as existing only if spans of that service and name are in the
//! store. The plan is computed whenever it is read and stores nothing.
//!
//! An SLI can be computed from spans when
//! * its valid events are spans (`source = span`), because the store holds spans only;
//! * spans of that service and name exist;
//! * every field its conditions use is a built-in of a span (`status_code`, `duration_ms`, `kind`,
//!   `name`, `service`) or an attribute that some such span carries.
//!
//! Only attribute *names* are looked at here, never their values. Text from the store that goes into
//! the plan (span names of the service) is redacted (R12).

use std::collections::BTreeSet;
use std::fmt;

use graph::{Direction, EdgeKind, NodeKind, StoredFact};
use rusqlite::{Connection, params};
use serde_json::Value;
use sre_core::redact::Redactor;
use sre_core::{EventSource, EvidenceLocator, Id, Sli};

use crate::stage::StageEngine;

/// Fields every span has, whatever attributes it carries.
const BUILT_IN: [&str; 7] = [
    "status_code",
    "duration_ms",
    "duration",
    "latency_ms",
    "kind",
    "name",
    "service",
];
/// Most spans of the service named in a note.
const MAX_NAMED: usize = 5;

#[derive(Debug)]
pub struct InstrumentationError(pub String);

impl fmt::Display for InstrumentationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "instrumentation plan: {}", self.0)
    }
}

impl std::error::Error for InstrumentationError {}

fn db(e: rusqlite::Error) -> InstrumentationError {
    InstrumentationError(e.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddKind {
    Span,
    Attribute,
    Metric,
}

/// One thing to add: what, where, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetryToAdd {
    pub kind: AddKind,
    pub name: String,
    /// The component or code location where it should be added.
    pub location: String,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instrumentation {
    /// Whether the spans in the store can compute the SLI as it stands.
    pub existing: bool,
    /// Span names present in the store that the SLI uses; empty when there are none.
    pub existing_spans: Vec<String>,
    pub to_add: Vec<TelemetryToAdd>,
}

fn has_attribute(
    c: &Connection,
    service: &str,
    span: &str,
    key: &str,
) -> Result<bool, InstrumentationError> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM spans s, json_each(s.attributes_json) j \
         WHERE s.service = ?1 AND s.name = ?2 AND j.key = ?3)",
        params![service, span, key],
        |r| r.get(0),
    )
    .map_err(db)
}

/// The plan for one SLI. `location` says where in the system it is measured, for example the
/// component and its code location; it is written into each thing to add.
pub fn plan(
    spans: &Connection,
    sli: &Sli,
    location: &str,
    redactor: &Redactor,
) -> Result<Instrumentation, InstrumentationError> {
    let (service, name) = (sli.valid.service.as_str(), sli.valid.name.as_str());
    let mut out = Instrumentation {
        existing: false,
        existing_spans: Vec::new(),
        to_add: Vec::new(),
    };
    if sli.valid.source == EventSource::Metric {
        out.to_add.push(TelemetryToAdd {
            kind: AddKind::Metric,
            name: redactor.redact(name),
            location: location.to_owned(),
            note: format!(
                "The valid events are the metric `{}` of {service}, and the workbench's store holds spans only, so a metric of this name has to be exported before this SLI can be computed.",
                redactor.redact(name)
            ),
        });
        return Ok(out);
    }
    let count: i64 = spans
        .query_row(
            "SELECT COUNT(*) FROM spans WHERE service = ?1 AND name = ?2",
            params![service, name],
            |r| r.get(0),
        )
        .map_err(db)?;
    if count == 0 {
        // Say what the service does have, so the gap is easy to see.
        let mut st = spans
            .prepare("SELECT name FROM spans WHERE service = ?1 GROUP BY name ORDER BY COUNT(*) DESC, name LIMIT ?2")
            .map_err(db)?;
        let named: Vec<String> = st
            .query_map(params![service, MAX_NAMED as i64], |r| {
                r.get::<_, String>(0)
            })
            .map_err(db)?
            .filter_map(Result::ok)
            .map(|n| redactor.redact(&n))
            .collect();
        let have = if named.is_empty() {
            format!("the store has no spans from `{service}` at all")
        } else {
            format!(
                "`{service}` has spans named {}",
                named
                    .iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        out.to_add.push(TelemetryToAdd {
            kind: AddKind::Span,
            name: redactor.redact(name),
            location: location.to_owned(),
            note: format!(
                "No span named `{}` from `{service}` is in the store; {have}.",
                redactor.redact(name)
            ),
        });
        return Ok(out);
    }
    out.existing_spans.push(name.to_owned());
    let mut fields: BTreeSet<&str> = BTreeSet::new();
    for c in sli.good.conditions.iter().chain(sli.valid.filters.iter()) {
        if !BUILT_IN.contains(&c.field.as_str()) {
            fields.insert(c.field.as_str());
        }
    }
    for field in fields {
        if !has_attribute(spans, service, name, field)? {
            out.to_add.push(TelemetryToAdd {
                kind: AddKind::Attribute,
                name: redactor.redact(field),
                location: location.to_owned(),
                note: format!(
                    "The spans named `{}` from `{service}` carry no attribute `{}`, which this SLI's conditions use.",
                    redactor.redact(name),
                    redactor.redact(field)
                ),
            });
        }
    }
    out.existing = out.to_add.is_empty();
    Ok(out)
}

/// A readable place to measure at: the component's name and, if it cites code, the file and lines.
fn location_of(engine: &StageEngine, component: &Id) -> String {
    let Ok(Some(node)) = engine.graph().get_node(component) else {
        return component.as_str().to_owned();
    };
    let name = node.body["name"].as_str().unwrap_or(component.as_str());
    let evidence = node
        .body
        .pointer("/envelope/evidence_ref")
        .and_then(Value::as_str);
    let code = evidence
        .and_then(|e| Id::new(e).ok())
        .and_then(|e| engine.graph().get_node(&e).ok().flatten())
        .and_then(|e| serde_json::from_value::<sre_core::Evidence>(e.body).ok())
        .and_then(|e| match e.locator {
            EvidenceLocator::Code {
                file,
                line_start,
                line_end,
                ..
            } => Some(format!("{file}:{line_start}-{line_end}")),
            _ => None,
        });
    match code {
        Some(c) => format!("{name} ({c})"),
        None => name.to_owned(),
    }
}

/// The plan of every SLI that has not been rejected, by id. The SLIs may still be `proposed`: this is
/// what a reviewer reads before deciding, not something a later stage builds on.
pub fn plan_all(
    engine: &StageEngine,
    redactor: &Redactor,
) -> Result<Vec<(Id, Instrumentation)>, InstrumentationError> {
    let mut slis: Vec<(Id, Sli)> = Vec::new();
    for status in [
        sre_core::Status::Proposed,
        sre_core::Status::Verified,
        sre_core::Status::Approved,
    ] {
        for f in engine
            .graph()
            .list_by_status(status)
            .map_err(|e| InstrumentationError(e.to_string()))?
        {
            if let StoredFact::Node(n) = f
                && n.kind == NodeKind::Sli
                && let Ok(s) = serde_json::from_value::<Sli>(n.body)
            {
                slis.push((n.id, s));
            }
        }
    }
    slis.sort_by(|a, b| a.0.cmp(&b.0));
    let conn = engine
        .conn()
        .map_err(|e| InstrumentationError(e.to_string()))?;
    let mut out = Vec::new();
    for (id, sli) in slis {
        let at = engine
            .graph()
            .neighbours(&id, Direction::Outgoing, Some(EdgeKind::MeasuredAt))
            .map_err(|e| InstrumentationError(e.to_string()))?
            .into_iter()
            .next()
            .map(|n| location_of(engine, &n.node.id))
            .unwrap_or_else(|| sli.valid.service.clone());
        out.push((id, plan(&conn, &sli, &at, redactor)?));
    }
    Ok(out)
}
