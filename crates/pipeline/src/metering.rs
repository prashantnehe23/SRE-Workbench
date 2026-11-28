//! Model-call records and the cost cap in the operational store (S2.6, R14).
//!
//! `StageEngine` implements [`llm::meter::CallLog`], so `llm::meter::Metered` writes `llm_calls`
//! rows and reads a run's spend and cap through the engine that owns the database (R17).

use llm::meter::{CallLog, CallRow, LogError};
use rusqlite::{OptionalExtension, params};
use sre_core::Stage;

use crate::stage::{StageEngine, StageError, db, stage_str};

fn log_err(e: impl std::fmt::Display) -> LogError {
    LogError(e.to_string())
}

impl StageEngine {
    /// The run's cost cap in USD.
    pub fn cost_cap(&self, run_id: &str) -> Result<f64, StageError> {
        let conn = self.conn()?;
        conn.query_row(
            "SELECT cost_cap_usd FROM runs WHERE id = ?1",
            [run_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(db("read cost cap"))?
        .ok_or_else(|| StageError::NotFound {
            run_id: run_id.to_owned(),
            stage: None,
        })
    }

    /// What the run's model calls have cost so far, in USD.
    pub fn spent(&self, run_id: &str) -> Result<f64, StageError> {
        let conn = self.conn()?;
        conn.query_row(
            "SELECT COALESCE(SUM(cost_usd), 0.0) FROM llm_calls WHERE run_id = ?1",
            [run_id],
            |r| r.get(0),
        )
        .map_err(db("read spend"))
    }

    /// Raise the run's cost cap so a stage that stopped with `cost_cap` can resume. The cap can
    /// only go up; the change is audited.
    pub fn raise_cost_cap(
        &self,
        run_id: &str,
        new_cap_usd: f64,
        actor: &str,
        now: i64,
    ) -> Result<(), StageError> {
        let current = self.cost_cap(run_id)?;
        if !new_cap_usd.is_finite() || new_cap_usd <= current {
            return Err(StageError::Db {
                context: "raise cost cap".into(),
                message: format!(
                    "the new cap {new_cap_usd} must be above the current cap {current}"
                ),
            });
        }
        let mut conn = self.conn()?;
        let tx = conn.transaction().map_err(db("begin raise cap"))?;
        tx.execute(
            "UPDATE runs SET cost_cap_usd = ?2 WHERE id = ?1",
            params![run_id, new_cap_usd],
        )
        .map_err(db("raise cost cap"))?;
        tx.execute(
            "INSERT INTO audit_log (actor, action, object, before_json, after_json, at) VALUES (?1, 'raise_cost_cap', ?2, ?3, ?4, ?5)",
            params![
                actor,
                format!("run {run_id}"),
                format!("{{\"cost_cap_usd\":{current}}}"),
                format!("{{\"cost_cap_usd\":{new_cap_usd}}}"),
                now
            ],
        )
        .map_err(db("audit raise cost cap"))?;
        tx.commit().map_err(db("commit raise cap"))
    }

    /// Share of a stage's first model answers that validated first time, over every run (feeds
    /// S11.1), or `None` if it has none. First calls are those with outcome `ok` or
    /// `schema_invalid`.
    pub fn schema_validity_rate(&self, stage: Stage) -> Result<Option<f64>, StageError> {
        let conn = self.conn()?;
        conn.query_row(
            "SELECT SUM(outcome = 'ok'), COUNT(*) FROM llm_calls \
             WHERE stage = ?1 AND outcome IN ('ok', 'schema_invalid')",
            [stage_str(stage)],
            |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, i64>(1)?)),
        )
        .map(|(ok, total)| (total > 0).then(|| ok.unwrap_or(0) as f64 / total as f64))
        .map_err(db("read validity rate"))
    }
}

impl CallLog for StageEngine {
    fn record(&self, row: &CallRow) -> Result<i64, LogError> {
        let conn = self.conn().map_err(log_err)?;
        conn.execute(
            "INSERT INTO llm_calls (run_id, stage, provider, model, input_tokens, output_tokens, latency_ms, cost_usd, outcome, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                row.run_id,
                stage_str(row.stage),
                row.provider.name().to_lowercase(),
                row.model,
                i64::try_from(row.input_tokens).map_err(log_err)?,
                i64::try_from(row.output_tokens).map_err(log_err)?,
                i64::try_from(row.latency_ms).map_err(log_err)?,
                row.cost_usd,
                row.outcome,
                row.created_at
            ],
        )
        .map_err(log_err)?;
        Ok(conn.last_insert_rowid())
    }

    fn set_outcome(&self, id: i64, outcome: &str) -> Result<(), LogError> {
        let conn = self.conn().map_err(log_err)?;
        conn.execute(
            "UPDATE llm_calls SET outcome = ?2 WHERE id = ?1",
            params![id, outcome],
        )
        .map_err(log_err)?;
        Ok(())
    }

    fn spent_usd(&self, run_id: &str) -> Result<f64, LogError> {
        self.spent(run_id).map_err(log_err)
    }

    fn cost_cap_usd(&self, run_id: &str) -> Result<f64, LogError> {
        self.cost_cap(run_id).map_err(log_err)
    }
}
