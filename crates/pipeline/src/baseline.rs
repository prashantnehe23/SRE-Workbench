//! The baseline run (S8.5): a simulation of one approved SLI, and its report.
//!
//! A stub is shaped from the spans in the store (a log-normal latency fitted to their durations
//! and the share that ended in error; stated defaults when there are too few), the open-loop load
//! generator drives it, and the SLI engine counts good and valid events exactly as it does for
//! spans. The report has p50, p95 and p99 (display only, R6), the ratio at the SLI's threshold, a
//! threshold explorer (the ratio at other thresholds, from the same run), and, if spans exist for
//! the SLI, the ratio they give, labelled observed.
//!
//! Everything here is synthetic (R8): the row and every bucket it writes carry `origin =
//! synthetic`, and the figures are never mixed with observed ones. Nothing here is a production
//! SLO input on its own.

use std::fmt;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sim::load::{Allowlist, LoadConfig, LoadError, Outcome};
use sim::stub::{Latency, Route, Stub, StubConfig};
use sre_core::{
    Comparison, Condition, ConditionValue, EventSource, Scalar, Sli, Status, sli_ratio,
};
use telemetry::sli_engine::{
    EngineError, Origin, SimulatedRequest, compute, events_from_simulation, events_from_spans,
    store_buckets,
};

/// The most requests a second a baseline may ask for (the design's target, R16).
pub const MAX_RATE_PER_SEC: u32 = 500;
/// The longest baseline, in seconds.
pub const MAX_DURATION_SECONDS: u64 = 3_600;
/// Fewer spans than this and the stub uses stated defaults instead of a fit.
const MIN_SPANS_TO_FIT: usize = 5;
/// The thresholds the explorer offers, as multiples of the SLI's own.
const EXPLORER_FACTORS: [f64; 7] = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0];
/// The fields a simulated request has.
const SIMULATED_FIELDS: [&str; 7] = [
    "status_code",
    "duration_ms",
    "duration",
    "latency_ms",
    "kind",
    "name",
    "service",
];
const DURATION_FIELDS: [&str; 3] = ["duration_ms", "duration", "latency_ms"];
/// The seed of the stub's random draws, so a run of the same spans repeats.
const SEED: u64 = 42;

/// Why a baseline could not be started.
#[derive(Debug)]
pub enum BaselineError {
    /// The SLI has not been approved (R4).
    NotApproved,
    /// The SLI cannot be simulated; says why.
    Unsupported(String),
    /// The target is not on the allowlist (R16).
    NotAllowed(String),
    /// The request makes no sense; says which part.
    Invalid(String),
    /// A simulation of this SLI is still running; says which.
    AlreadyRunning(String),
    Db(rusqlite::Error),
}

impl fmt::Display for BaselineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BaselineError::NotApproved => write!(
                f,
                "the SLI is not approved yet; approve the SLI stage before running a baseline"
            ),
            BaselineError::Unsupported(m) => write!(f, "the SLI cannot be simulated: {m}"),
            BaselineError::NotAllowed(m) => write!(f, "the target is not allowed (R16): {m}"),
            BaselineError::Invalid(m) => write!(f, "the simulation is not valid: {m}"),
            BaselineError::AlreadyRunning(id) => write!(
                f,
                "simulation {id} of this SLI is still running; wait for it to end"
            ),
            BaselineError::Db(e) => write!(f, "the store could not be read or written: {e}"),
        }
    }
}

impl std::error::Error for BaselineError {}

impl From<rusqlite::Error> for BaselineError {
    fn from(e: rusqlite::Error) -> Self {
        BaselineError::Db(e)
    }
}

impl From<EngineError> for BaselineError {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::MetricSource => BaselineError::Unsupported(
                "it counts a metric, and only spans can be simulated".into(),
            ),
            EngineError::Db(e) => BaselineError::Db(e),
            EngineError::Histogram(m) => BaselineError::Unsupported(m),
        }
    }
}

/// What a person asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct SimulationParams {
    pub arrival_rate_per_second: u32,
    pub duration_seconds: u64,
    /// A target of the person's own (must be allowlisted); `None` uses the built-in stub.
    pub target: Option<String>,
}

/// How the built-in stub behaves, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct StubShape {
    pub median_ms: f64,
    pub sigma: f64,
    pub error_rate: f64,
    /// A sentence saying where the shape came from, shown with the report.
    pub basis: String,
}

/// Where a run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Done,
    Failed,
    Aborted,
}

impl RunStatus {
    fn as_str(self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Done => "done",
            RunStatus::Failed => "failed",
            RunStatus::Aborted => "aborted",
        }
    }

    fn parse(s: &str) -> RunStatus {
        match s {
            "done" => RunStatus::Done,
            "failed" => RunStatus::Failed,
            "aborted" => RunStatus::Aborted,
            _ => RunStatus::Running,
        }
    }
}

/// The ratio at one threshold, in the units of the SLI's threshold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThresholdPoint {
    pub threshold: f64,
    pub ratio: Option<f64>,
}

/// What the spans in the store give for the same SLI (labelled observed in every display).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservedRatio {
    pub ratio: Option<f64>,
    pub valid: u64,
}

/// The report of a finished run. Percentiles are for display only (R6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Baseline {
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub good: u64,
    pub valid: u64,
    pub ratio: Option<f64>,
    pub threshold: Option<sre_core::Threshold>,
    pub threshold_explorer: Vec<ThresholdPoint>,
    pub observed: Option<ObservedRatio>,
}

/// A simulation as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct Simulation {
    pub id: String,
    pub sli_id: String,
    pub status: RunStatus,
    /// Always `synthetic` (R8).
    pub origin: String,
    pub baseline: Option<Baseline>,
    pub failure_reason: Option<String>,
    /// How the stub was shaped.
    pub basis: String,
}

/// A simulation that has been checked and stored as `running`, ready to [`run`].
#[derive(Debug)]
pub struct Prepared {
    id: String,
    sli: Sli,
    params: SimulationParams,
    shape: StubShape,
    started_ms: i64,
}

impl Prepared {
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// Fit the stub to the stored spans of the SLI's service and span name.
pub fn fit_stub(conn: &Connection, sli: &Sli) -> Result<StubShape, BaselineError> {
    let mut stmt = conn.prepare(
        "SELECT end_unix_nano - start_unix_nano, status_code FROM spans WHERE service = ?1 AND name = ?2",
    )?;
    let rows = stmt
        .query_map(params![sli.valid.service, sli.valid.name], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if rows.len() < MIN_SPANS_TO_FIT {
        return Ok(StubShape {
            median_ms: 100.0,
            sigma: 0.3,
            error_rate: 0.0,
            basis: format!(
                "fewer than {MIN_SPANS_TO_FIT} spans of {} {} in the store, so the stub uses a default: median 100 ms, spread 0.30, no errors",
                sli.valid.service, sli.valid.name
            ),
        });
    }
    let logs: Vec<f64> = rows
        .iter()
        .map(|(d, _)| (*d as f64 / 1_000_000.0).max(0.001).ln())
        .collect();
    let n = logs.len() as f64;
    let mean = logs.iter().sum::<f64>() / n;
    let var = logs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n;
    let sigma = var.sqrt().clamp(0.0, 3.0);
    let errors = rows
        .iter()
        .filter(|(_, s)| {
            s.as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("error"))
        })
        .count();
    let error_rate = errors as f64 / n;
    let median_ms = mean.exp();
    Ok(StubShape {
        median_ms,
        sigma,
        error_rate,
        basis: format!(
            "stub shaped from {} spans of {} {} in the store: median {:.0} ms, spread {:.2}, {:.1}% errors",
            rows.len(),
            sli.valid.service,
            sli.valid.name,
            median_ms,
            sigma,
            error_rate * 100.0
        ),
    })
}

fn check_simulatable(sli: &Sli) -> Result<(), BaselineError> {
    if sli.envelope.status != Status::Approved {
        return Err(BaselineError::NotApproved);
    }
    if sli.valid.source != EventSource::Span {
        return Err(BaselineError::Unsupported(
            "it counts a metric, and only spans can be simulated".into(),
        ));
    }
    for c in sli.valid.filters.iter().chain(sli.good.conditions.iter()) {
        if !SIMULATED_FIELDS.contains(&c.field.as_str()) {
            return Err(BaselineError::Unsupported(format!(
                "its conditions use `{}`, and a simulated request has only {}",
                c.field,
                SIMULATED_FIELDS.join(", ")
            )));
        }
    }
    Ok(())
}

/// Check the request and store it as `running`. Nothing is stored if anything is wrong.
pub fn prepare(
    conn: &Connection,
    project_id: &str,
    sli: &Sli,
    p: &SimulationParams,
    id: &str,
    now_ms: i64,
) -> Result<Prepared, BaselineError> {
    check_simulatable(sli)?;
    if p.arrival_rate_per_second == 0 || p.arrival_rate_per_second > MAX_RATE_PER_SEC {
        return Err(BaselineError::Invalid(format!(
            "the arrival rate must be from 1 to {MAX_RATE_PER_SEC} requests a second, got {}",
            p.arrival_rate_per_second
        )));
    }
    if p.duration_seconds == 0 || p.duration_seconds > MAX_DURATION_SECONDS {
        return Err(BaselineError::Invalid(format!(
            "the duration must be from 1 to {MAX_DURATION_SECONDS} seconds, got {}",
            p.duration_seconds
        )));
    }
    let mut target_host = None;
    if let Some(t) = &p.target {
        let uri = Allowlist::loopback().check(t).map_err(|e| match e {
            LoadError::NotAllowed(m) => BaselineError::NotAllowed(m),
            LoadError::Invalid(m) => BaselineError::Invalid(m),
        })?;
        // Only the host is kept: an address can carry a user name and password (R12).
        target_host = uri.host().map(str::to_owned);
    }
    let running: Option<String> = conn
        .query_row(
            "SELECT id FROM simulations WHERE project_id = ?1 AND sli_id = ?2 AND status = 'running' LIMIT 1",
            params![project_id, sli.id.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = running {
        return Err(BaselineError::AlreadyRunning(id));
    }
    let mut shape = fit_stub(conn, sli)?;
    if let Some(host) = &target_host {
        shape.basis = format!(
            "sent to your own target ({host}); the built-in stub was not used, so no stub was shaped from the spans in the store"
        );
    }
    let config = json!({
        "arrival_rate_per_second": p.arrival_rate_per_second,
        "duration_seconds": p.duration_seconds,
        "target_host": target_host,
        "stub": {"median_ms": shape.median_ms, "sigma": shape.sigma, "error_rate": shape.error_rate},
        "basis": shape.basis,
    });
    conn.execute(
        "INSERT INTO simulations (id, project_id, sli_id, config_json, status, origin, started_at) \
         VALUES (?1, ?2, ?3, ?4, 'running', 'synthetic', ?5)",
        params![id, project_id, sli.id.as_str(), config.to_string(), now_ms],
    )?;
    Ok(Prepared {
        id: id.to_owned(),
        sli: sli.clone(),
        params: p.clone(),
        shape,
        started_ms: now_ms,
    })
}

/// The SLI with its duration threshold replaced, for the explorer. `None` when it has no
/// duration condition to move.
fn with_threshold(sli: &Sli, value: f64) -> Option<Sli> {
    let mut moved = false;
    let mut copy = sli.clone();
    for c in &mut copy.good.conditions {
        if is_duration_bound(c) {
            c.value = ConditionValue::One(Scalar::Number(value));
            moved = true;
        }
    }
    moved.then_some(copy)
}

fn is_duration_bound(c: &Condition) -> bool {
    DURATION_FIELDS.contains(&c.field.as_str())
        && matches!(
            c.op,
            Comparison::Lt | Comparison::Lte | Comparison::Gt | Comparison::Gte
        )
        && matches!(&c.value, ConditionValue::One(Scalar::Number(_)))
}

/// The number the SLI's duration condition uses now.
fn duration_bound(sli: &Sli) -> Option<f64> {
    sli.good
        .conditions
        .iter()
        .find_map(|c| match (&c.value, is_duration_bound(c)) {
            (ConditionValue::One(Scalar::Number(n)), true) => Some(*n),
            _ => None,
        })
}

fn finish(
    conn: &Connection,
    id: &str,
    status: RunStatus,
    baseline: Option<&Baseline>,
    reason: Option<&str>,
    now_ms: i64,
) -> Result<(), rusqlite::Error> {
    let baseline_json = baseline.and_then(|b| serde_json::to_string(b).ok());
    conn.execute(
        "UPDATE simulations SET status = ?2, baseline_json = ?3, failure_reason = ?4, finished_at = ?5 WHERE id = ?1",
        params![id, status.as_str(), baseline_json, reason, now_ms],
    )?;
    Ok(())
}

fn unix_nanos(ms: i64) -> i64 {
    ms.saturating_mul(1_000_000)
}

/// Run a prepared simulation to the end and store its report. Never fails: a problem is recorded
/// as `failed` with its reason.
pub async fn run(conn: &mut Connection, prepared: Prepared) -> Simulation {
    let outcome = execute(conn, &prepared).await;
    let finished_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(prepared.started_ms, |d| {
            i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
        });
    let (status, baseline, reason) = match outcome {
        Ok((baseline, None)) => (RunStatus::Done, Some(baseline), None),
        Ok((_, Some(why))) => (RunStatus::Aborted, None, Some(why)),
        Err(why) => (RunStatus::Failed, None, Some(why)),
    };
    if let Err(e) = finish(
        conn,
        &prepared.id,
        status,
        baseline.as_ref(),
        reason.as_deref(),
        finished_ms,
    ) {
        return Simulation {
            id: prepared.id,
            sli_id: prepared.sli.id.as_str().to_owned(),
            status: RunStatus::Failed,
            origin: "synthetic".into(),
            baseline: None,
            failure_reason: Some(format!("the report could not be stored: {e}")),
            basis: prepared.shape.basis,
        };
    }
    Simulation {
        id: prepared.id,
        sli_id: prepared.sli.id.as_str().to_owned(),
        status,
        origin: "synthetic".into(),
        baseline,
        failure_reason: reason,
        basis: prepared.shape.basis,
    }
}

/// The run itself: the baseline, and the reason it stopped early if it did.
async fn execute(
    conn: &mut Connection,
    p: &Prepared,
) -> Result<(Baseline, Option<String>), String> {
    let (url, stub) = match &p.params.target {
        Some(t) => (t.clone(), None),
        None => {
            let route = Route {
                method: "POST".into(),
                path: "/call".into(),
                status: 200,
                body: "ok".into(),
                latency: Latency::LogNormal {
                    median_ms: p.shape.median_ms,
                    sigma: p.shape.sigma,
                },
                error_rate: p.shape.error_rate,
                error_status: 500,
            };
            let stub = Stub::start(
                StubConfig {
                    routes: vec![route],
                    seed: SEED,
                },
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            )
            .await
            .map_err(|e| e.to_string())?;
            (format!("http://{}/call", stub.addr()), Some(stub))
        }
    };
    let report = sim::load::run(
        LoadConfig {
            url,
            method: "POST".into(),
            headers: Default::default(),
            body: None,
            variables: Default::default(),
            rate_per_sec: p.params.arrival_rate_per_second,
            duration_ms: p.params.duration_seconds * 1000,
            timeout_ms: 5_000,
            seed: SEED,
        },
        &Allowlist::loopback(),
    )
    .await
    .map_err(|e| e.to_string());
    if let Some(stub) = stub {
        stub.shutdown().await;
    }
    let report = report?;
    if let Some(why) = report.aborted.clone() {
        return Ok((empty_baseline(&p.sli), Some(why)));
    }

    let start_ns = unix_nanos(p.started_ms);
    let results: Vec<SimulatedRequest> = report
        .samples
        .iter()
        .map(|s| SimulatedRequest {
            id: format!("{}:{}", p.id, s.seq),
            completed_unix_nano: start_ns + ((s.scheduled_ms + s.latency_ms) * 1_000_000.0) as i64,
            latency_ms: s.latency_ms,
            status: match s.outcome {
                Outcome::Status(code) => Some(code),
                _ => None,
            },
        })
        .collect();
    let events = events_from_simulation(&p.sli, &results);
    let computed = compute(&p.sli, events.clone()).map_err(|e| e.to_string())?;
    store_buckets(conn, &p.sli.id, &p.id, Origin::Synthetic, &computed)
        .map_err(|e| e.to_string())?;
    let (good, valid) = totals(&computed);

    let mut explorer = Vec::new();
    if let (Some(base), Some(_)) = (duration_bound(&p.sli), &p.sli.threshold) {
        for f in EXPLORER_FACTORS {
            let t = base * f;
            if let Some(moved) = with_threshold(&p.sli, t) {
                let c = compute(&moved, events.clone()).map_err(|e| e.to_string())?;
                let (g, v) = totals(&c);
                explorer.push(ThresholdPoint {
                    threshold: t,
                    ratio: sli_ratio(g, v),
                });
            }
        }
    }

    let observed = observed_of(conn, &p.sli).map_err(|e| e.to_string())?;
    let pct = computed.percentiles();
    Ok((
        Baseline {
            p50_ms: pct.map_or(0.0, |x| x.p50_ms),
            p95_ms: pct.map_or(0.0, |x| x.p95_ms),
            p99_ms: pct.map_or(0.0, |x| x.p99_ms),
            good,
            valid,
            ratio: sli_ratio(good, valid),
            threshold: p.sli.threshold.clone(),
            threshold_explorer: explorer,
            observed,
        },
        None,
    ))
}

fn totals(c: &telemetry::sli_engine::Computation) -> (u64, u64) {
    c.buckets
        .values()
        .fold((0, 0), |(g, v), b| (g + b.good, v + b.valid))
}

fn empty_baseline(sli: &Sli) -> Baseline {
    Baseline {
        p50_ms: 0.0,
        p95_ms: 0.0,
        p99_ms: 0.0,
        good: 0,
        valid: 0,
        ratio: None,
        threshold: sli.threshold.clone(),
        threshold_explorer: vec![],
        observed: None,
    }
}

/// What the spans in the store give for this SLI, stored as observed; `None` if there are none.
fn observed_of(conn: &mut Connection, sli: &Sli) -> Result<Option<ObservedRatio>, EngineError> {
    let events = events_from_spans(conn, sli)?;
    let c = compute(sli, events)?;
    let (good, valid) = totals(&c);
    if valid == 0 {
        return Ok(None);
    }
    store_buckets(conn, &sli.id, "telemetry", Origin::Observed, &c)?;
    Ok(Some(ObservedRatio {
        ratio: sli_ratio(good, valid),
        valid,
    }))
}

fn row_to_simulation(r: &rusqlite::Row<'_>) -> rusqlite::Result<Simulation> {
    let config: String = r.get(3)?;
    let basis = serde_json::from_str::<serde_json::Value>(&config)
        .ok()
        .and_then(|v| v["basis"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let baseline: Option<String> = r.get(4)?;
    let status: String = r.get(1)?;
    Ok(Simulation {
        id: r.get(0)?,
        sli_id: r.get(2)?,
        status: RunStatus::parse(&status),
        origin: r.get(5)?,
        baseline: baseline.and_then(|b| serde_json::from_str(&b).ok()),
        failure_reason: r.get(6)?,
        basis,
    })
}

/// One simulation of a project, or `None` if there is no such one.
pub fn get(
    conn: &Connection,
    project_id: &str,
    id: &str,
) -> Result<Option<Simulation>, BaselineError> {
    Ok(conn
        .query_row(
            "SELECT id, status, sli_id, config_json, baseline_json, origin, failure_reason FROM simulations WHERE id = ?1 AND project_id = ?2",
            params![id, project_id],
            row_to_simulation,
        )
        .optional()?)
}

/// The most recent finished simulation of an SLI that has a report, if any.
pub fn latest_done(
    conn: &Connection,
    project_id: &str,
    sli_id: &str,
) -> Result<Option<Simulation>, BaselineError> {
    Ok(conn
        .query_row(
            "SELECT id, status, sli_id, config_json, baseline_json, origin, failure_reason FROM simulations \
             WHERE project_id = ?1 AND sli_id = ?2 AND status = 'done' AND baseline_json IS NOT NULL \
             ORDER BY started_at DESC, id DESC LIMIT 1",
            params![project_id, sli_id],
            row_to_simulation,
        )
        .optional()?)
}

/// Whether the project holds any simulation, and so any synthetic data (R8).
pub fn has_simulations(conn: &Connection, project_id: &str) -> Result<bool, BaselineError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM simulations WHERE project_id = ?1",
        [project_id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// Mark every simulation still `running` as failed: the process that was running it has gone.
/// Returns how many there were.
pub fn fail_interrupted(conn: &Connection, now_ms: i64) -> Result<usize, BaselineError> {
    Ok(conn.execute(
        "UPDATE simulations SET status = 'failed', failure_reason = 'the server stopped while this simulation was running', finished_at = ?1 WHERE status = 'running'",
        [now_ms],
    )?)
}
