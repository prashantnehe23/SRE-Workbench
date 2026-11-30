//! How each agreed SLO is doing now (S10.1, S10.2): compliance, budget left, burn rate, projected
//! exhaustion and a state for the marker colour. Every figure comes from `sre_core::budget` (R13);
//! this module only finds the buckets and puts the results in the API's shape.
//!
//! Which buckets: imported telemetry when the SLI has any in the window, otherwise the latest
//! finished simulation of this project for the SLI. The label says which (R8): `observed` or
//! `synthetic`; the two are never added together.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sre_core::Target;
use sre_core::budget::{
    BudgetState, Counts, RECENT_MINUTES, WINDOW_SECONDS, budget_remaining, budget_remaining_events,
    burn_rate, compliance, exhaustion_at_ms, recent_counts, state, time_to_exhaustion,
    window_counts,
};

use crate::slo::{self, SloError, SloRecord};
use crate::stage::StageEngine;

/// An SLO's status, as the API's `SloStatus`, and the state alone for markers.
pub struct Status {
    pub slo_id: String,
    pub sli_id: String,
    pub state: BudgetState,
    pub json: Value,
}

pub fn state_text(s: BudgetState) -> &'static str {
    match s {
        BudgetState::Healthy => "healthy",
        BudgetState::Burning => "burning",
        BudgetState::Exhausted => "exhausted",
        BudgetState::NoData => "no_data",
    }
}

fn store(e: impl std::fmt::Display) -> SloError {
    SloError::Store(e.to_string())
}

/// One 1-minute bucket: start in unix seconds, good, valid.
type Bucket = (i64, u64, u64);

/// The 1-minute buckets of the last 30 days, and what they are.
fn buckets(
    conn: &Connection,
    project_id: &str,
    sli_id: &str,
    now: i64,
) -> Result<(Vec<Bucket>, &'static str), SloError> {
    let from = now - WINDOW_SECONDS;
    let read = |source: &str| -> Result<Vec<Bucket>, SloError> {
        let mut stmt = conn
            .prepare(
                "SELECT bucket_start, good, valid FROM sli_buckets \
                 WHERE sli_id = ?1 AND source = ?2 AND bucket_start > ?3 AND bucket_start <= ?4",
            )
            .map_err(store)?;
        let rows = stmt
            .query_map(params![sli_id, source, from, now], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?.max(0).unsigned_abs(),
                    r.get::<_, i64>(2)?.max(0).unsigned_abs(),
                ))
            })
            .map_err(store)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(store)
    };
    let observed = read("telemetry")?;
    if observed.iter().any(|(_, _, valid)| *valid > 0) {
        return Ok((observed, "observed"));
    }
    let sim: Option<String> = conn
        .query_row(
            "SELECT id FROM simulations WHERE project_id = ?1 AND sli_id = ?2 AND status = 'done' \
             ORDER BY started_at DESC, id DESC LIMIT 1",
            params![project_id, sli_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(store)?;
    match sim {
        Some(id) => Ok((read(&id)?, "synthetic")),
        None => Ok((vec![], "synthetic")),
    }
}

/// The status of one agreed SLO at `now` (unix seconds).
pub fn status_of(
    conn: &Connection,
    project_id: &str,
    record: &SloRecord,
    now: i64,
) -> Result<Status, SloError> {
    let slo_id = record.slo["id"].as_str().unwrap_or_default().to_owned();
    let target = record.slo["target"]
        .as_f64()
        .and_then(|t| Target::new(t).ok())
        .ok_or_else(|| store("the SLO has no valid target"))?;
    let (rows, origin) = buckets(conn, project_id, &record.sli_id, now)?;
    let window: Counts = window_counts(rows.iter().copied(), now);
    let recent = recent_counts(rows.iter().copied(), now, RECENT_MINUTES);
    let (st, json) = figures(&slo_id, target, window, recent, now, origin);
    Ok(Status {
        slo_id,
        sli_id: record.sli_id.clone(),
        state: st,
        json,
    })
}

/// The API's `SloStatus` from the counts of the 30-day window and of the recent hour. Pure: this is
/// the one place the figures are put together, and a fixture of its output is shared with the UI
/// tests (S10.2).
pub fn figures(
    slo_id: &str,
    target: Target,
    window: Counts,
    recent: Counts,
    now: i64,
    origin: &str,
) -> (BudgetState, Value) {
    let st = state(target, window, recent);
    let exhaustion = exhaustion_at_ms(now, time_to_exhaustion(target, window, recent));
    (
        st,
        json!({
            "slo_id": slo_id,
            "state": state_text(st),
            "target": target.get(),
            "compliance": compliance(window),
            "budget_remaining_ratio": budget_remaining(target, window),
            "budget_remaining_events": budget_remaining_events(target, window),
            "burn_rate": burn_rate(target, recent),
            "projected_exhaustion": exhaustion,
            "origin": origin,
        }),
    )
}

/// Every agreed SLO of the project, and whether the project holds any simulation (R8).
pub fn for_project(
    engine: &StageEngine,
    project_id: &str,
    now: i64,
) -> Result<(Vec<Status>, bool), SloError> {
    let records = slo::list(engine, project_id)?;
    let conn = engine.conn().map_err(store)?;
    let mut out = Vec::new();
    for r in &records {
        out.push(status_of(&conn, project_id, r, now)?);
    }
    let synthetic = crate::baseline::has_simulations(&conn, project_id).map_err(store)?;
    Ok((out, synthetic))
}
