//! The SLI engine (S8.4, R6): the same arithmetic whatever the data came from.
//!
//! An SLI is good events over valid events. [`compute`] takes events, keeps the valid ones (the
//! SLI's service, span name and filters), decides which of those are good (every good condition
//! holds) and counts both per 1-minute bucket. A span is bucketed by when it ENDED, so the order
//! the events arrive in does not matter, and an event seen twice (same id) counts once.
//!
//! Events come from the span store ([`events_from_spans`]) or from a simulation run
//! ([`events_from_simulation`]); both become the same [`Event`], so numbers from either are
//! comparable. A latency histogram is kept per computation for p50, p95 and p99. Those are for
//! display only: the SLI itself is the ratio, never a percentile (R6).
//!
//! Span attributes can carry credentials (R12). They are read only to evaluate conditions and
//! are never copied into a result, an error or a log.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use hdrhistogram::Histogram;
use rusqlite::{Connection, params};
use serde_json::Value;
use sre_core::{Comparison, Condition, ConditionValue, EventSource, Id, Scalar, Sli, Tenet};

const NANOS_PER_SEC: i64 = 1_000_000_000;
const BUCKET_SECS: i64 = 60;
/// The histogram records microseconds up to one hour, to three significant figures.
const MAX_MICROS: u64 = 3_600_000_000;

/// Why an SLI could not be computed or stored.
#[derive(Debug)]
pub enum EngineError {
    /// The SLI counts a metric; only spans and simulation results can be counted here.
    MetricSource,
    /// The latency histogram could not be built.
    Histogram(String),
    Db(rusqlite::Error),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::MetricSource => write!(
                f,
                "the SLI counts a metric, and the store holds spans only, so it cannot be computed"
            ),
            EngineError::Histogram(m) => write!(f, "the latency histogram could not be built: {m}"),
            EngineError::Db(e) => write!(f, "the store could not be read or written: {e}"),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<rusqlite::Error> for EngineError {
    fn from(e: rusqlite::Error) -> Self {
        EngineError::Db(e)
    }
}

/// Where the numbers came from (R8). Stored with every bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A simulation: always labelled so.
    Synthetic,
    /// Imported production-like telemetry.
    Observed,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Synthetic => "synthetic",
            Origin::Observed => "observed",
        }
    }
}

/// One event, whatever it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Identifies the event; a second event with the same id is a duplicate and is ignored.
    pub id: String,
    pub service: String,
    pub name: String,
    pub kind: String,
    /// `ok`, `error` or `unset`; compared without regard to case.
    pub status_code: String,
    pub duration_ms: f64,
    /// When it ended, in nanoseconds since the epoch: this decides its bucket.
    pub end_unix_nano: i64,
    pub attributes: serde_json::Map<String, Value>,
}

/// The counts of one bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    pub good: u64,
    pub valid: u64,
}

/// p50, p95 and p99 of the valid events' durations, for display only.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Percentiles {
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    /// How many durations the histogram holds.
    pub count: u64,
}

/// The result of one computation.
#[derive(Debug, Clone)]
pub struct Computation {
    /// Counts by the unix second at the start of the minute; minutes with no valid event are absent.
    pub buckets: BTreeMap<i64, Counts>,
    histogram: Histogram<u64>,
}

impl Computation {
    /// The latency percentiles (display only), or `None` when no valid event was seen.
    pub fn percentiles(&self) -> Option<Percentiles> {
        if self.histogram.is_empty() {
            return None;
        }
        let ms = |q: f64| self.histogram.value_at_quantile(q) as f64 / 1000.0;
        Some(Percentiles {
            p50_ms: ms(0.50),
            p95_ms: ms(0.95),
            p99_ms: ms(0.99),
            count: self.histogram.len(),
        })
    }
}

/// A field's value as a condition sees it.
enum Field {
    Number(f64),
    Text(String),
    Bool(bool),
}

fn field(e: &Event, name: &str) -> Option<(Field, bool)> {
    // The bool says whether text is compared without regard to case.
    match name {
        "status_code" => Some((Field::Text(e.status_code.clone()), true)),
        "kind" => Some((Field::Text(e.kind.clone()), true)),
        "name" => Some((Field::Text(e.name.clone()), false)),
        "service" => Some((Field::Text(e.service.clone()), false)),
        "duration_ms" | "duration" | "latency_ms" => Some((Field::Number(e.duration_ms), false)),
        other => match e.attributes.get(other)? {
            Value::Number(n) => n.as_f64().map(|n| (Field::Number(n), false)),
            Value::String(s) => Some((Field::Text(s.clone()), false)),
            Value::Bool(b) => Some((Field::Bool(*b), false)),
            _ => None,
        },
    }
}

fn same(f: &Field, ci: bool, s: &Scalar) -> bool {
    match (f, s) {
        (Field::Number(a), Scalar::Number(b)) => a == b,
        (Field::Text(a), Scalar::Text(b)) => {
            if ci {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        }
        (Field::Bool(a), Scalar::Bool(b)) => a == b,
        _ => false,
    }
}

/// Does the condition hold for the event? A field the event does not have never satisfies one:
/// what cannot be shown is not counted as good.
fn holds(c: &Condition, e: &Event) -> bool {
    let Some((f, ci)) = field(e, &c.field) else {
        return false;
    };
    let members: Vec<&Scalar> = match &c.value {
        ConditionValue::One(s) => vec![s],
        ConditionValue::Many(v) => v.iter().collect(),
    };
    let any = || members.iter().any(|s| same(&f, ci, s));
    match c.op {
        Comparison::Eq | Comparison::In => any(),
        Comparison::Neq | Comparison::NotIn => !any(),
        Comparison::Lt | Comparison::Lte | Comparison::Gt | Comparison::Gte => {
            let (Field::Number(a), Some(Scalar::Number(b))) = (&f, members.first().copied()) else {
                return false;
            };
            match c.op {
                Comparison::Lt => a < b,
                Comparison::Lte => a <= b,
                Comparison::Gt => a > b,
                _ => a >= b,
            }
        }
    }
}

fn bucket_start(end_unix_nano: i64) -> i64 {
    end_unix_nano
        .div_euclid(NANOS_PER_SEC)
        .div_euclid(BUCKET_SECS)
        * BUCKET_SECS
}

/// A throughput SLI whose threshold is a rate (`20 requests/s`) counts seconds, not requests: a
/// second with traffic is a valid event, and it is good when at least that many requests were
/// served in it. Seconds with no traffic are not valid events, so a quiet period burns no budget.
/// Still good over valid, still counted in 1-minute buckets (R6). `None` for every other SLI.
pub fn per_second_minimum(sli: &Sli) -> Option<f64> {
    let t = sli.threshold.as_ref()?;
    (sli.tenet == Tenet::Throughput && t.is_rate()).then_some(t.value)
}

/// Count the SLI's good and valid events per minute.
pub fn compute(
    sli: &Sli,
    events: impl IntoIterator<Item = Event>,
) -> Result<Computation, EngineError> {
    if sli.valid.source != EventSource::Span {
        return Err(EngineError::MetricSource);
    }
    let mut buckets: BTreeMap<i64, Counts> = BTreeMap::new();
    let mut histogram = Histogram::<u64>::new_with_bounds(1, MAX_MICROS, 3)
        .map_err(|e| EngineError::Histogram(e.to_string()))?;
    let mut seen: HashSet<String> = HashSet::new();
    let per_second = per_second_minimum(sli);
    // Per second with traffic: how many requests were served (met the good conditions).
    let mut seconds: BTreeMap<i64, u64> = BTreeMap::new();
    for e in events {
        if e.service != sli.valid.service || e.name != sli.valid.name {
            continue;
        }
        if !sli.valid.filters.iter().all(|c| holds(c, &e)) {
            continue;
        }
        if !seen.insert(e.id.clone()) {
            continue; // a duplicate: the first copy counted
        }
        if per_second.is_some() {
            let served = seconds
                .entry(e.end_unix_nano.div_euclid(NANOS_PER_SEC))
                .or_default();
            if sli.good.conditions.iter().all(|c| holds(c, &e)) {
                *served += 1;
            }
        } else {
            let b = buckets.entry(bucket_start(e.end_unix_nano)).or_default();
            b.valid += 1;
            if sli.good.conditions.iter().all(|c| holds(c, &e)) {
                b.good += 1;
            }
        }
        if e.duration_ms.is_finite() && e.duration_ms >= 0.0 {
            let micros = ((e.duration_ms * 1000.0).round() as u64).clamp(1, MAX_MICROS);
            let _ = histogram.record(micros);
        }
    }
    if let Some(minimum) = per_second {
        for (second, served) in seconds {
            let b = buckets
                .entry(second.div_euclid(BUCKET_SECS) * BUCKET_SECS)
                .or_default();
            b.valid += 1;
            if served as f64 >= minimum {
                b.good += 1;
            }
        }
    }
    Ok(Computation { buckets, histogram })
}

/// The stored spans of the SLI's service and span name, as events.
pub fn events_from_spans(conn: &Connection, sli: &Sli) -> Result<Vec<Event>, EngineError> {
    if sli.valid.source != EventSource::Span {
        return Err(EngineError::MetricSource);
    }
    let mut stmt = conn.prepare(
        "SELECT trace_id, span_id, service, name, kind, start_unix_nano, end_unix_nano, status_code, attributes_json \
         FROM spans WHERE service = ?1 AND name = ?2",
    )?;
    let rows = stmt.query_map(params![sli.valid.service, sli.valid.name], |r| {
        let trace: String = r.get(0)?;
        let span: String = r.get(1)?;
        let start: i64 = r.get(5)?;
        let end: i64 = r.get(6)?;
        let status: Option<String> = r.get(7)?;
        let attrs: Option<String> = r.get(8)?;
        Ok(Event {
            id: format!("{trace}:{span}"),
            service: r.get(2)?,
            name: r.get(3)?,
            kind: r.get(4)?,
            status_code: status.unwrap_or_else(|| "unset".to_owned()),
            // A span that ends before it starts (clock skew) has no usable duration: it stays a
            // valid event, but no duration condition can show it good.
            duration_ms: if end >= start {
                (end - start) as f64 / 1_000_000.0
            } else {
                f64::NAN
            },
            end_unix_nano: end,
            attributes: attrs
                .and_then(|a| serde_json::from_str::<Value>(&a).ok())
                .and_then(|v| match v {
                    Value::Object(m) => Some(m),
                    _ => None,
                })
                .unwrap_or_default(),
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// One request of a simulation run, as the load generator saw it.
#[derive(Debug, Clone, PartialEq)]
pub struct SimulatedRequest {
    pub id: String,
    /// When its answer ended (or it failed), in nanoseconds since the epoch.
    pub completed_unix_nano: i64,
    /// From when it was due to the end of its answer.
    pub latency_ms: f64,
    /// The HTTP status of the answer; `None` when there was none (connection failed, timed out).
    pub status: Option<u16>,
}

/// Simulation results as events of the SLI's own service and span name. A request with no answer,
/// or an answer of 500 or more, has status `error`; anything else is `ok`.
pub fn events_from_simulation(sli: &Sli, results: &[SimulatedRequest]) -> Vec<Event> {
    results
        .iter()
        .map(|r| Event {
            id: r.id.clone(),
            service: sli.valid.service.clone(),
            name: sli.valid.name.clone(),
            kind: "client".to_owned(),
            status_code: match r.status {
                Some(s) if s < 500 => "ok",
                _ => "error",
            }
            .to_owned(),
            duration_ms: r.latency_ms,
            end_unix_nano: r.completed_unix_nano,
            attributes: serde_json::Map::new(),
        })
        .collect()
}

/// Store the buckets for `(sli, source)`, replacing any stored before (R18), each with its origin
/// (R8). `source` is a simulation id, or `telemetry`. Returns how many buckets were written.
pub fn store_buckets(
    conn: &mut Connection,
    sli_id: &Id,
    source: &str,
    origin: Origin,
    computation: &Computation,
) -> Result<usize, EngineError> {
    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM sli_buckets WHERE sli_id = ?1 AND source = ?2",
        params![sli_id.as_str(), source],
    )?;
    for (start, c) in &computation.buckets {
        tx.execute(
            "INSERT INTO sli_buckets (sli_id, source, bucket_start, good, valid, origin) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![sli_id.as_str(), source, start, c.good as i64, c.valid as i64, origin.as_str()],
        )?;
    }
    tx.commit()?;
    Ok(computation.buckets.len())
}
