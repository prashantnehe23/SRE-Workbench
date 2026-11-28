//! Trace-derived topology (S3.4, R3): call edges read from stored spans, no model involved.
//!
//! * **Synchronous.** A `client` span in one service whose child is a `server` span in another is
//!   a call that blocks the caller: a `CALLS` edge `client service -> server service`, counted by
//!   the number of such span pairs.
//! * **Asynchronous.** A `consumer` span carries links to the `producer` span that published the
//!   message (a consumer is joined to its producer by links, not by parents). Each consumer span
//!   whose link resolves to a producer span in another service is one message on the edge
//!   `producer service -> consumer service`, counted once however many links it has. Consumer
//!   spans whose links resolve to no producer span at all are counted, not guessed
//!   ([`Derived::unattributed_consumers`]).
//! * **Protocol** is read from the client (or producer) span: `rpc.system` (gRPC), an HTTP method,
//!   `db.system` or `messaging.system`; `unknown` if none is present. Where an edge's spans disagree
//!   the most frequent protocol wins.
//!
//! Only those few protocol attributes are ever read from a span. Attributes can carry credentials
//! (URLs, headers, SQL), so nothing else is read or copied into a fact (R12).
//!
//! The facts are candidates (`source = trace`, stage `topology`, status `proposed`), each with a
//! `Trace` evidence node naming one span that shows it. S3.5 reconciles them with the manifest.

use std::collections::BTreeMap;
use std::fmt;

use rusqlite::Connection;
use sre_core::{
    CallMode, Calls, Confidence, Evidence, EvidenceLocator, EvidenceRef, FactEnvelope, Id, Service,
    Source, Stage, Timestamp,
};

#[derive(Debug, Clone, PartialEq)]
pub struct TopologyError(pub String);

impl fmt::Display for TopologyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "topology: {}", self.0)
    }
}

impl std::error::Error for TopologyError {}

fn db(e: rusqlite::Error) -> TopologyError {
    TopologyError(e.to_string())
}

#[derive(Debug, Clone, PartialEq)]
pub struct DerivedService {
    pub service: Service,
    pub evidence: Evidence,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DerivedCall {
    pub calls: Calls,
    pub evidence: Evidence,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Derived {
    pub services: Vec<DerivedService>,
    pub calls: Vec<DerivedCall>,
    /// Consumer spans with no link that resolves to a stored producer span.
    pub unattributed_consumers: u64,
}

/// How sure the traces make us: more observations, more confidence, from 0.725 for one call up
/// to 0.95 for ten or more. A judgement, not a calibrated probability.
fn confidence(count: u64) -> f64 {
    0.7 + 0.25 * (count.min(10) as f64) / 10.0
}

/// A `Trace` evidence node. `scope` names what it supports (`service:checkout`, or
/// `edge:checkout>payment`), so a service and an edge that cite the same span, or two edges that
/// do, never share an evidence id while their confidences differ.
fn evidence(
    scope: &str,
    trace_id: &str,
    span_id: &str,
    confidence: f64,
    now: Timestamp,
) -> Option<Evidence> {
    let id = Id::new(format!("evidence:trace:{scope}:{trace_id}:{span_id}")).ok()?;
    let envelope = FactEnvelope::new(
        Source::Trace,
        Confidence::new(confidence).ok()?,
        EvidenceRef::new(id.as_str()).ok()?,
        Stage::Topology,
        now,
    );
    Some(Evidence {
        id,
        locator: EvidenceLocator::Trace {
            trace_id: trace_id.to_owned(),
            span_id: span_id.to_owned(),
        },
        envelope,
    })
}

/// A protocol name as stored in a fact. These attribute values come from the traced system, so
/// only a short plain name passes (R12); anything else is `unknown`.
fn plain(value: String) -> Option<String> {
    let v = value.to_lowercase();
    (!v.is_empty()
        && v.len() <= 32
        && v.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        }))
    .then_some(v)
}

fn protocol(
    rpc: Option<String>,
    http: Option<String>,
    db: Option<String>,
    msg: Option<String>,
) -> String {
    if let Some(r) = rpc.filter(|r| !r.is_empty()) {
        return plain(r).unwrap_or_else(|| "unknown".into());
    }
    if http.is_some_and(|h| !h.is_empty()) {
        return "http".into();
    }
    if let Some(other) = [db, msg].into_iter().flatten().find(|v| !v.is_empty()) {
        return plain(other).unwrap_or_else(|| "unknown".into());
    }
    "unknown".into()
}

/// The most frequent protocol; ties go to the alphabetically first.
fn majority(votes: &BTreeMap<String, u64>) -> String {
    votes
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
        .map_or_else(|| "unknown".into(), |(p, _)| p.clone())
}

struct EdgeAgg {
    count: u64,
    votes: BTreeMap<String, u64>,
    example: (String, String),
}

/// Derive services and call edges from the spans stored in `conn`, as facts stamped `now`.
pub fn derive(conn: &Connection, now: Timestamp) -> Result<Derived, TopologyError> {
    // Synchronous edges: client span -> server span in another service.
    let mut sync: BTreeMap<(String, String), EdgeAgg> = BTreeMap::new();
    {
        let mut st = conn
            .prepare(
                "SELECT c.service, s.service, \
                    COALESCE(json_extract(c.attributes_json, '$.\"rpc.system.name\"'), json_extract(c.attributes_json, '$.\"rpc.system\"')), \
                    COALESCE(json_extract(c.attributes_json, '$.\"http.request.method\"'), json_extract(c.attributes_json, '$.\"http.method\"')), \
                    json_extract(c.attributes_json, '$.\"db.system\"'), \
                    json_extract(c.attributes_json, '$.\"messaging.system\"'), \
                    c.trace_id, c.span_id \
                 FROM spans s JOIN spans c ON c.trace_id = s.trace_id AND c.span_id = s.parent_span_id \
                 WHERE s.kind = 'server' AND c.kind = 'client' AND c.service <> s.service",
            )
            .map_err(db)?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    protocol(r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?),
                    (r.get::<_, String>(6)?, r.get::<_, String>(7)?),
                ))
            })
            .map_err(db)?;
        for row in rows {
            let (from, to, proto, example) = row.map_err(db)?;
            let agg = sync.entry((from, to)).or_insert_with(|| EdgeAgg {
                count: 0,
                votes: BTreeMap::new(),
                example: example.clone(),
            });
            agg.count += 1;
            *agg.votes.entry(proto).or_default() += 1;
            if example < agg.example {
                agg.example = example;
            }
        }
    }

    // Asynchronous edges: consumer span -> (its links) -> producer span in another service. A
    // consumer counts once per edge however many links it has.
    let mut asyn: BTreeMap<(String, String), EdgeAgg> = BTreeMap::new();
    let mut counted: std::collections::BTreeSet<(String, String, String)> =
        std::collections::BTreeSet::new();
    {
        let mut st = conn
            .prepare(
                "SELECT DISTINCT p.service, c.service, c.trace_id || ':' || c.span_id, \
                    COALESCE(json_extract(p.attributes_json, '$.\"messaging.system\"'), json_extract(c.attributes_json, '$.\"messaging.system\"')), \
                    p.trace_id, p.span_id \
                 FROM spans c, json_each(c.links_json) l \
                 JOIN spans p ON p.trace_id = json_extract(l.value, '$.trace_id') AND p.span_id = json_extract(l.value, '$.span_id') \
                 WHERE c.kind = 'consumer' AND p.kind = 'producer' AND p.service <> c.service",
            )
            .map_err(db)?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3).ok(),
                    (r.get::<_, String>(4)?, r.get::<_, String>(5)?),
                ))
            })
            .map_err(db)?;
        for row in rows {
            let (from, to, consumer, system, example) = row.map_err(db)?;
            let new_message = counted.insert((from.clone(), to.clone(), consumer));
            let agg = asyn.entry((from, to)).or_insert_with(|| EdgeAgg {
                count: 0,
                votes: BTreeMap::new(),
                example: example.clone(),
            });
            if new_message {
                agg.count += 1;
                *agg.votes
                    .entry(system.and_then(plain).unwrap_or_else(|| "unknown".into()))
                    .or_default() += 1;
            }
            if example < agg.example {
                agg.example = example;
            }
        }
    }
    let attributed: i64 = conn
        .query_row(
            "SELECT COUNT(DISTINCT c.trace_id || ':' || c.span_id) \
             FROM spans c, json_each(c.links_json) l \
             JOIN spans p ON p.trace_id = json_extract(l.value, '$.trace_id') AND p.span_id = json_extract(l.value, '$.span_id') \
             WHERE c.kind = 'consumer' AND p.kind = 'producer'",
            [],
            |r| r.get(0),
        )
        .map_err(db)?;
    let consumers: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM spans WHERE kind = 'consumer'",
            [],
            |r| r.get(0),
        )
        .map_err(db)?;

    // One edge per ordered pair: if a pair is seen both ways, the synchronous call is the one that
    // blocks the caller, so it is kept.
    let mut calls = Vec::new();
    let mut all: Vec<((String, String), EdgeAgg, CallMode)> = Vec::new();
    for (k, v) in sync {
        all.push((k, v, CallMode::Sync));
    }
    for (k, v) in asyn {
        if !all.iter().any(|(existing, _, _)| *existing == k) {
            all.push((k, v, CallMode::Async));
        }
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    for ((from, to), agg, mode) in all {
        let conf = confidence(agg.count);
        let (Some(ev), Ok(from), Ok(to)) = (
            evidence(
                &format!("edge:{from}>{to}"),
                &agg.example.0,
                &agg.example.1,
                conf,
                now,
            ),
            Id::new(format!("service:{from}")),
            Id::new(format!("service:{to}")),
        ) else {
            continue;
        };
        let Ok(c) = Confidence::new(conf) else {
            continue;
        };
        let Ok(r) = EvidenceRef::new(ev.id.as_str()) else {
            continue;
        };
        calls.push(DerivedCall {
            calls: Calls {
                from,
                to,
                protocol: majority(&agg.votes),
                mode,
                call_count: Some(agg.count),
                timeout_ms: None,
                retries: None,
                envelope: FactEnvelope::new(Source::Trace, c, r, Stage::Topology, now),
            },
            evidence: ev,
        });
    }

    // Every service seen in the spans, with its first span (by id) as evidence.
    let mut services = Vec::new();
    {
        let mut st = conn
            .prepare(
                "SELECT service, trace_id, span_id FROM ( \
                    SELECT service, trace_id, span_id, \
                        ROW_NUMBER() OVER (PARTITION BY service ORDER BY trace_id, span_id) AS rn FROM spans) \
                 WHERE rn = 1 ORDER BY service",
            )
            .map_err(db)?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(db)?;
        for row in rows {
            let (name, trace, span) = row.map_err(db)?;
            let (Some(ev), Ok(id)) = (
                evidence(&format!("service:{name}"), &trace, &span, 1.0, now),
                Id::new(format!("service:{name}")),
            ) else {
                continue;
            };
            let Ok(r) = EvidenceRef::new(ev.id.as_str()) else {
                continue;
            };
            let Ok(c) = Confidence::new(1.0) else {
                continue;
            };
            services.push(DerivedService {
                service: Service {
                    id,
                    name,
                    envelope: FactEnvelope::new(Source::Trace, c, r, Stage::Topology, now),
                },
                evidence: ev,
            });
        }
    }

    Ok(Derived {
        services,
        calls,
        unattributed_consumers: u64::try_from(consumers - attributed.min(consumers)).unwrap_or(0),
    })
}
