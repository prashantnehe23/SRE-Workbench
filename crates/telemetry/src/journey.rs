//! Which services and calls a journey uses, read from stored spans (S5.1, R3: a query, no model).
//!
//! A journey's entry point is a service and the name of the server span it opens, for example
//! `frontend POST /api/checkout`. A *journey trace* is a trace that contains such a span. From each
//! entry span the scan follows only downstream:
//!
//! * to child spans, and
//! * from a `producer` span to the `consumer` spans that link to it (a consumer is joined to its
//!   producer by links, not by parents, and may sit in another trace; it still counts for the
//!   producer's journey trace).
//!
//! What calls the entry point (a load generator, a proxy) is therefore never part of the journey,
//! and neither is a trace that does not pass the entry point.
//!
//! A call is the same pair of spans S3.4 reads: a `client` span whose `server` child is in another
//! service (synchronous), or a producer and a consumer linked to it in another service
//! (asynchronous). Counts are in journey traces, once per trace however often the call happens.
//! Nothing but service names, span names and kinds is read from a span (R12).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

use rusqlite::{Connection, params};

#[derive(Debug, Clone, PartialEq)]
pub struct JourneyError(pub String);

impl fmt::Display for JourneyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "journey traces: {}", self.0)
    }
}

impl std::error::Error for JourneyError {}

fn db(context: &'static str) -> impl Fn(rusqlite::Error) -> JourneyError {
    move |e| JourneyError(format!("{context}: {e}"))
}

/// Where a journey starts: the service and the name of its server span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryPoint {
    pub service: String,
    pub span_name: String,
}

impl EntryPoint {
    /// Parse `"<service> <span name>"`, for example `frontend POST /api/checkout`.
    pub fn parse(text: &str) -> Result<Self, JourneyError> {
        let text = text.trim();
        match text.split_once(char::is_whitespace) {
            Some((service, name)) if !name.trim().is_empty() => Ok(Self {
                service: service.to_owned(),
                span_name: name.trim().to_owned(),
            }),
            _ => Err(JourneyError(format!(
                "entry point {text:?} must be a service name then a span name, e.g. `frontend POST /api/checkout`"
            ))),
        }
    }
}

/// What the journey traces touch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JourneyTraces {
    /// Number of journey traces (distinct trace ids that contain the entry span).
    pub traces: u64,
    /// Each service reached (the entry service included) and the number of journey traces it is in.
    pub services: BTreeMap<String, u64>,
    /// Each `(from, to)` call seen and the number of journey traces it is in.
    pub calls: BTreeMap<(String, String), u64>,
}

struct Span {
    trace: String,
    id: String,
    service: String,
    kind: String,
}

/// Scan the spans in `conn` for the journey that starts at `entry`.
pub fn scan(conn: &Connection, entry: &EntryPoint) -> Result<JourneyTraces, JourneyError> {
    // Entry spans, grouped by trace.
    let mut roots: BTreeMap<String, Vec<Span>> = BTreeMap::new();
    {
        let mut st = conn
            .prepare(
                "SELECT trace_id, span_id, service, kind FROM spans \
                 WHERE service = ?1 AND name = ?2 AND kind = 'server' ORDER BY trace_id, span_id",
            )
            .map_err(db("read entry spans"))?;
        let rows = st
            .query_map(params![entry.service, entry.span_name], |r| {
                Ok(Span {
                    trace: r.get(0)?,
                    id: r.get(1)?,
                    service: r.get(2)?,
                    kind: r.get(3)?,
                })
            })
            .map_err(db("read entry spans"))?;
        for row in rows {
            let s = row.map_err(db("read entry spans"))?;
            roots.entry(s.trace.clone()).or_default().push(s);
        }
    }
    let mut out = JourneyTraces {
        traces: roots.len() as u64,
        ..JourneyTraces::default()
    };
    if roots.is_empty() {
        return Ok(out);
    }

    // Consumers by the producer span they link to.
    let mut consumers: HashMap<(String, String), Vec<Span>> = HashMap::new();
    {
        let mut st = conn
            .prepare(
                "SELECT trace_id, span_id, service, links_json FROM spans \
                 WHERE kind = 'consumer' AND links_json IS NOT NULL ORDER BY trace_id, span_id",
            )
            .map_err(db("read consumer spans"))?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(db("read consumer spans"))?;
        for row in rows {
            let (trace, id, service, links) = row.map_err(db("read consumer spans"))?;
            let links: Vec<serde_json::Value> = serde_json::from_str(&links).unwrap_or_default();
            let mut linked = BTreeSet::new();
            for l in &links {
                if let (Some(t), Some(s)) = (
                    l.get("trace_id").and_then(|v| v.as_str()),
                    l.get("span_id").and_then(|v| v.as_str()),
                ) {
                    linked.insert((t.to_owned(), s.to_owned()));
                }
            }
            for key in linked {
                consumers.entry(key).or_default().push(Span {
                    trace: trace.clone(),
                    id: id.clone(),
                    service: service.clone(),
                    kind: "consumer".into(),
                });
            }
        }
    }

    let mut children = conn
        .prepare(
            "SELECT span_id, service, kind FROM spans WHERE trace_id = ?1 AND parent_span_id = ?2",
        )
        .map_err(db("read child spans"))?;

    for starts in roots.into_values() {
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut services: BTreeSet<String> = BTreeSet::new();
        let mut calls: BTreeSet<(String, String)> = BTreeSet::new();
        let mut queue: VecDeque<Span> = VecDeque::new();
        for s in starts {
            if seen.insert((s.trace.clone(), s.id.clone())) {
                queue.push_back(s);
            }
        }
        while let Some(s) = queue.pop_front() {
            services.insert(s.service.clone());
            let kids: Vec<Span> = children
                .query_map(params![s.trace, s.id], |r| {
                    Ok(Span {
                        trace: s.trace.clone(),
                        id: r.get(0)?,
                        service: r.get(1)?,
                        kind: r.get(2)?,
                    })
                })
                .map_err(db("read child spans"))?
                .collect::<Result<_, _>>()
                .map_err(db("read child spans"))?;
            for k in kids {
                if s.kind == "client" && k.kind == "server" && k.service != s.service {
                    calls.insert((s.service.clone(), k.service.clone()));
                }
                if seen.insert((k.trace.clone(), k.id.clone())) {
                    queue.push_back(k);
                }
            }
            if s.kind == "producer" {
                for c in consumers
                    .remove(&(s.trace.clone(), s.id.clone()))
                    .unwrap_or_default()
                {
                    if c.service != s.service {
                        calls.insert((s.service.clone(), c.service.clone()));
                    }
                    if seen.insert((c.trace.clone(), c.id.clone())) {
                        queue.push_back(c);
                    }
                }
            }
        }
        for s in services {
            *out.services.entry(s).or_default() += 1;
        }
        for c in calls {
            *out.calls.entry(c).or_default() += 1;
        }
    }
    Ok(out)
}
