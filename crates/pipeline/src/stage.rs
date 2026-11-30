//! The stage state machine (S2.1).
//!
//! A run has nine stages. Each is `pending` until started, then moves through the states below.
//! Only six transitions are legal; anything else is refused and changes nothing.
//!
//! ```text
//! pending --start--> running --complete--> awaiting_approval --approve--> approved
//!    ^                  |                         |
//!    |                  +--fail--> failed         +--reject--> pending (facts rejected)
//!    |                              |
//!    +-----------(reject)           +--start--> running   (resume)
//! ```
//!
//! **No partial output.** A stage's facts go to the graph store in one atomic batch (R17: facts
//! live in the graph, state in SQLite, so the two cannot share one transaction). To stay safe
//! across a crash, the engine first records in SQLite which facts it is about to write. If the
//! process dies mid-stage, [`StageEngine::recover`] finds the stage still `running`, marks the
//! facts it may have written `rejected` and the stage `failed`. A crash therefore leaves either
//! the previous state or `failed`, never half a stage that anything downstream can read.
//!
//! **Idempotence (R18).** Facts are upserted on their natural keys, so running a stage again
//! (after a failure, a crash or a rejection) replaces its facts and never duplicates them.
//!
//! **R2.** A stage may only write `proposed` facts stamped with its own stage; anything else fails
//! the stage as `invalid_output` before a single fact is written.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use graph::{Batch, EdgeKey, EdgeKind, FactKey, GraphError, GraphStore};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sre_core::{Id, Stage, Status};

/// The nine stages in pipeline order.
pub const ORDER: [Stage; 9] = [
    Stage::Journey,
    Stage::Topology,
    Stage::Code,
    Stage::ServiceView,
    Stage::Fmea,
    Stage::Sli,
    Stage::Baseline,
    Stage::Slo,
    Stage::Dashboard,
];

/// Where a stage stands. The names match the API and the `stage_runs.status` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StageStatus {
    Pending,
    Running,
    AwaitingApproval,
    Approved,
    Failed,
}

impl StageStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Approved => "approved",
            Self::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Pending,
            Self::Running,
            Self::AwaitingApproval,
            Self::Approved,
            Self::Failed,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
    }
}

/// Something that happens to a stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Event {
    Start,
    Complete,
    Fail,
    Approve,
    Reject,
}

/// A point at which tests can make the engine "crash", to prove a crash leaves no partial output.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashPoint {
    /// After the write intent is recorded, before any fact is written.
    BeforeGraphWrite,
    /// After the facts are written, before the stage is marked `awaiting_approval`.
    AfterGraphWrite,
    /// After a stage is marked `approved`, before its facts are (see the gate).
    AfterApprovalFlip,
    /// After more output is recorded on an awaiting stage, before its facts are written.
    BeforeExtendWrite,
}

#[derive(Debug)]
pub enum StageError {
    /// The event is not allowed in the stage's current state.
    IllegalTransition {
        stage: Option<Stage>,
        from: StageStatus,
        event: Event,
    },
    NotFound {
        run_id: String,
        stage: Option<Stage>,
    },
    /// The graph store failed.
    Graph(GraphError),
    /// SQLite failed or held something unreadable.
    Db { context: String, message: String },
    /// The stage's output broke a rule; nothing was written and the stage is `failed`.
    BadOutput { reason: String },
    /// A simulated crash (tests only).
    Crashed(CrashPoint),
    /// The stage before it is not approved (R4), so it may not start.
    Blocked { stage: Stage, previous: Stage },
    /// More output was offered to a stage that is not running.
    NotRunning { stage: Stage, status: StageStatus },
}

impl StageError {
    pub(crate) fn at(self, stage: Stage) -> Self {
        match self {
            Self::IllegalTransition { from, event, .. } => Self::IllegalTransition {
                stage: Some(stage),
                from,
                event,
            },
            other => other,
        }
    }
}

impl fmt::Display for StageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IllegalTransition { stage, from, event } => {
                let which = stage.map_or(String::new(), |s| format!("stage {} ", stage_str(s)));
                write!(
                    f,
                    "{which}is {} and cannot take the event {event:?}",
                    from.as_str()
                )
            }
            Self::NotFound { run_id, stage } => match stage {
                Some(s) => write!(f, "run {run_id} has no stage {}", stage_str(*s)),
                None => write!(f, "run {run_id} does not exist"),
            },
            Self::Graph(e) => write!(f, "{e}"),
            Self::Db { context, message } => write!(f, "stage store: {context}: {message}"),
            Self::BadOutput { reason } => write!(f, "invalid stage output: {reason}"),
            Self::Crashed(p) => write!(f, "simulated crash at {p:?}"),
            Self::Blocked { stage, previous } => write!(
                f,
                "stage {} cannot start: stage {} is not approved yet. A named person must approve {} first",
                stage_str(*stage),
                stage_str(*previous),
                stage_str(*previous)
            ),
            Self::NotRunning { stage, status } => write!(
                f,
                "stage {} is {} and takes no more output; only a running stage can",
                stage_str(*stage),
                status.as_str()
            ),
        }
    }
}

impl std::error::Error for StageError {}

impl From<GraphError> for StageError {
    fn from(e: GraphError) -> Self {
        Self::Graph(e)
    }
}

/// The state machine itself: what each event does in each state.
pub fn next_status(from: StageStatus, event: Event) -> Result<StageStatus, StageError> {
    use Event::*;
    use StageStatus::*;
    match (from, event) {
        (Pending, Start) | (Failed, Start) => Ok(Running),
        (Running, Complete) => Ok(AwaitingApproval),
        (Running, Fail) => Ok(Failed),
        (AwaitingApproval, Approve) => Ok(Approved),
        (AwaitingApproval, Reject) => Ok(Pending),
        _ => Err(StageError::IllegalTransition {
            stage: None,
            from,
            event,
        }),
    }
}

/// One stage of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageState {
    pub stage: Stage,
    pub status: StageStatus,
    pub failure_reason: Option<String>,
    /// When the stage last changed (unix milliseconds), if it has ever run.
    pub updated_at: Option<i64>,
}

/// A stage that [`StageEngine::recover`] found interrupted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovered {
    pub run_id: String,
    pub stage: Stage,
}

/// The facts a stage is about to write, recorded before it writes them.
#[derive(Serialize, Deserialize)]
struct Intent {
    nodes: Vec<String>,
    edges: Vec<EdgeIntent>,
}

#[derive(Serialize, Deserialize)]
struct EdgeIntent {
    kind: String,
    from: String,
    to: String,
}

impl Intent {
    fn of(batch: &Batch) -> Self {
        Self {
            nodes: batch
                .nodes
                .iter()
                .map(|n| n.id.as_str().to_owned())
                .collect(),
            edges: batch
                .edges
                .iter()
                .map(|e| EdgeIntent {
                    kind: e.kind.as_str().to_owned(),
                    from: e.from.as_str().to_owned(),
                    to: e.to.as_str().to_owned(),
                })
                .collect(),
        }
    }

    /// What was recorded before (if anything) plus `add`, each fact once.
    fn merged(existing: Option<&str>, add: Self) -> Result<Self, StageError> {
        let mut out = match existing {
            Some(text) => serde_json::from_str::<Self>(text).map_err(|e| StageError::Db {
                context: "read write intent".into(),
                message: e.to_string(),
            })?,
            None => Self {
                nodes: Vec::new(),
                edges: Vec::new(),
            },
        };
        let have_nodes: std::collections::HashSet<String> = out.nodes.iter().cloned().collect();
        for n in add.nodes {
            if !have_nodes.contains(&n) {
                out.nodes.push(n);
            }
        }
        let have_edges: std::collections::HashSet<(String, String, String)> = out
            .edges
            .iter()
            .map(|e| (e.kind.clone(), e.from.clone(), e.to.clone()))
            .collect();
        for e in add.edges {
            if !have_edges.contains(&(e.kind.clone(), e.from.clone(), e.to.clone())) {
                out.edges.push(e);
            }
        }
        Ok(out)
    }

    fn keys(&self) -> Result<Vec<FactKey>, StageError> {
        let bad = |what: &str| StageError::Db {
            context: "read write intent".into(),
            message: format!("invalid {what}"),
        };
        let mut keys = Vec::new();
        for n in &self.nodes {
            keys.push(FactKey::Node(
                Id::new(n.as_str()).map_err(|_| bad("node id"))?,
            ));
        }
        for e in &self.edges {
            let kind = EdgeKind::parse(&e.kind).ok_or_else(|| bad("edge kind"))?;
            let (from, to) = (
                Id::new(e.from.as_str()).map_err(|_| bad("edge end"))?,
                Id::new(e.to.as_str()).map_err(|_| bad("edge end"))?,
            );
            keys.push(FactKey::Edge(EdgeKey::new(kind, from, to)));
        }
        Ok(keys)
    }
}

/// The API name of a stage, such as `service_view`.
pub fn stage_str(stage: Stage) -> String {
    serde_json::to_value(stage)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// A stage from its API name, such as `service_view`.
pub fn parse_stage(s: &str) -> Option<Stage> {
    serde_json::from_value(serde_json::Value::String(s.to_owned())).ok()
}

pub(crate) fn db(context: &'static str) -> impl Fn(rusqlite::Error) -> StageError {
    move |e| StageError::Db {
        context: context.into(),
        message: e.to_string(),
    }
}

struct Row {
    status: StageStatus,
    failure_reason: Option<String>,
    output_json: Option<String>,
    started_at: Option<i64>,
    finished_at: Option<i64>,
}

impl Row {
    fn state(&self, stage: Stage) -> StageState {
        StageState {
            stage,
            status: self.status,
            failure_reason: self.failure_reason.clone(),
            updated_at: self.finished_at.or(self.started_at),
        }
    }
}

/// One stage of a run. When `project` is set, the run must belong to that project: a run of any
/// other project is reported as not found, so one project's engine can never touch another's.
fn load(
    conn: &Connection,
    project: Option<&str>,
    run_id: &str,
    stage: Stage,
) -> Result<Row, StageError> {
    let found = conn
        .query_row(
            "SELECT s.status, s.failure_reason, s.output_json, s.started_at, s.finished_at
             FROM stage_runs s JOIN runs r ON r.id = s.run_id
             WHERE s.run_id = ?1 AND s.stage = ?2 AND (?3 IS NULL OR r.project_id = ?3)",
            params![run_id, stage_str(stage), project],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                ))
            },
        )
        .optional()
        .map_err(db("read stage"))?;
    let (status, failure_reason, output_json, started_at, finished_at) =
        found.ok_or(StageError::NotFound {
            run_id: run_id.into(),
            stage: Some(stage),
        })?;
    let status = StageStatus::parse(&status).ok_or_else(|| StageError::Db {
        context: "read stage".into(),
        message: format!("unknown status `{status}`"),
    })?;
    Ok(Row {
        status,
        failure_reason,
        output_json,
        started_at,
        finished_at,
    })
}

type CrashHook = Arc<dyn Fn(CrashPoint) -> bool + Send + Sync>;

/// Runs stages and keeps their state. One engine per process.
pub struct StageEngine {
    db: Mutex<Connection>,
    graph: Arc<dyn GraphStore>,
    crash: Option<CrashHook>,
    /// When set, `recover` looks only at this project's runs (each project has its own graph).
    project: Option<String>,
    /// Held while a person's change to a stage's output (an edit or a rejection of one rule) or a
    /// decision on the stage runs, so a change never races an approval.
    changes: Mutex<()>,
}

impl StageEngine {
    pub fn new(db: Connection, graph: Arc<dyn GraphStore>) -> Self {
        Self {
            db: Mutex::new(db),
            graph,
            crash: None,
            project: None,
            changes: Mutex::new(()),
        }
    }

    /// Serialise a change to a stage's output with decisions on it. Hold the guard for the whole
    /// check-then-write.
    pub(crate) fn change_guard(&self) -> Result<std::sync::MutexGuard<'_, ()>, StageError> {
        self.changes.lock().map_err(|_| StageError::Db {
            context: "lock stage changes".into(),
            message: "mutex poisoned".into(),
        })
    }

    /// Limit recovery to the runs of one project. All projects share the operational database but
    /// each has its own graph, so an engine must only recover stages whose facts live in its graph.
    #[must_use]
    pub fn with_project(mut self, project_id: &str) -> Self {
        self.project = Some(project_id.to_owned());
        self
    }

    /// The project this engine is limited to, if it was built with one.
    pub fn project_id(&self) -> Option<&str> {
        self.project.as_deref()
    }

    /// The graph store the engine writes facts to.
    pub fn graph(&self) -> &Arc<dyn GraphStore> {
        &self.graph
    }

    /// Make the engine "crash" where `hook` returns true. For tests.
    #[doc(hidden)]
    #[must_use]
    pub fn with_crash_hook(mut self, hook: CrashHook) -> Self {
        self.crash = Some(hook);
        self
    }

    pub(crate) fn conn(&self) -> Result<MutexGuard<'_, Connection>, StageError> {
        self.db.lock().map_err(|_| StageError::Db {
            context: "lock".into(),
            message: "mutex poisoned".into(),
        })
    }

    /// Read one stage, releasing the lock before returning so callers can take it again.
    fn row(&self, run_id: &str, stage: Stage) -> Result<Row, StageError> {
        let conn = self.conn()?;
        load(&conn, self.project.as_deref(), run_id, stage)
    }

    fn crashes_at(&self, point: CrashPoint) -> bool {
        self.crash.as_ref().is_some_and(|hook| hook(point))
    }

    /// Start a run: one row for the run and nine `pending` stages, in one transaction. The project
    /// must exist.
    pub fn create_run(
        &self,
        run_id: &str,
        project_id: &str,
        journey_id: &str,
        now: i64,
    ) -> Result<(), StageError> {
        if self
            .project
            .as_deref()
            .is_some_and(|mine| mine != project_id)
        {
            return Err(StageError::Db {
                context: "create run".into(),
                message: format!("this engine serves another project, not `{project_id}`"),
            });
        }
        let mut conn = self.conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db("begin run"))?;
        tx.execute(
            "INSERT INTO runs (id, project_id, journey_id, status, started_at) VALUES (?1, ?2, ?3, 'running', ?4)",
            params![run_id, project_id, journey_id, now],
        )
        .map_err(db("create run"))?;
        for stage in ORDER {
            let name = stage_str(stage);
            tx.execute(
                "INSERT INTO stage_runs (id, run_id, stage, status) VALUES (?1, ?2, ?3, 'pending')",
                params![format!("{run_id}:{name}"), run_id, name],
            )
            .map_err(db("create stage"))?;
        }
        tx.commit().map_err(db("commit run"))
    }

    pub fn status(&self, run_id: &str, stage: Stage) -> Result<StageState, StageError> {
        Ok(self.row(run_id, stage)?.state(stage))
    }

    /// All nine stages of a run, in pipeline order.
    pub fn stages(&self, run_id: &str) -> Result<Vec<StageState>, StageError> {
        let conn = self.conn()?;
        let exists = conn
            .query_row(
                "SELECT 1 FROM runs WHERE id = ?1 AND (?2 IS NULL OR project_id = ?2)",
                params![run_id, self.project],
                |_| Ok(()),
            )
            .optional()
            .map_err(db("read run"))?
            .is_some();
        if !exists {
            return Err(StageError::NotFound {
                run_id: run_id.into(),
                stage: None,
            });
        }
        ORDER
            .into_iter()
            .map(|stage| Ok(load(&conn, self.project.as_deref(), run_id, stage)?.state(stage)))
            .collect()
    }

    /// Apply `event`, checking it against the state machine and changing the row in one step.
    fn apply(
        &self,
        run_id: &str,
        stage: Stage,
        event: Event,
        now: i64,
        reason: Option<&str>,
    ) -> Result<(), StageError> {
        self.apply_with(run_id, stage, event, now, reason, &|_| Ok(()))
    }

    /// [`apply`](Self::apply), also running `extra` inside the same transaction, so whatever it
    /// writes (an approval record, an audit entry) commits or rolls back together with the change.
    fn apply_with(
        &self,
        run_id: &str,
        stage: Stage,
        event: Event,
        now: i64,
        reason: Option<&str>,
        extra: &dyn Fn(&rusqlite::Transaction<'_>) -> Result<(), StageError>,
    ) -> Result<(), StageError> {
        let mut conn = self.conn()?;
        // IMMEDIATE takes the write lock at the start instead of upgrading a read lock later, so two
        // connections cannot fail each other with SQLITE_BUSY half way through.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db("begin transition"))?;
        let current = load(&tx, self.project.as_deref(), run_id, stage)?;
        let next = next_status(current.status, event).map_err(|e| e.at(stage))?;
        // Each event sets the columns it owns; `status = ?old` makes the change refuse to apply if
        // something else moved the stage in the meantime.
        let set = match event {
            Event::Start => {
                "failure_reason = NULL, output_json = NULL, started_at = ?3, finished_at = NULL"
            }
            Event::Complete => "finished_at = ?3",
            Event::Fail => "failure_reason = ?5, finished_at = ?3",
            Event::Approve => "finished_at = ?3",
            Event::Reject => {
                "failure_reason = NULL, output_json = NULL, started_at = NULL, finished_at = NULL"
            }
        };
        let sql = format!(
            "UPDATE stage_runs SET status = ?6, {set} WHERE run_id = ?1 AND stage = ?2 AND status = ?4"
        );
        let changed = tx
            .execute(
                &sql,
                params![
                    run_id,
                    stage_str(stage),
                    now,
                    current.status.as_str(),
                    reason,
                    next.as_str()
                ],
            )
            .map_err(db("change stage"))?;
        if changed != 1 {
            return Err(StageError::Db {
                context: "change stage".into(),
                message: "the stage changed while it was being updated".into(),
            });
        }
        extra(&tx)?;
        tx.commit().map_err(db("commit transition"))
    }

    /// `pending` or `failed` to `running`. A failed stage resumes; its old failure reason is cleared.
    pub fn start(&self, run_id: &str, stage: Stage, now: i64) -> Result<(), StageError> {
        self.apply(run_id, stage, Event::Start, now, None)
    }

    /// `running` to `failed`, with a reason such as `cost_cap` or `timeout`.
    pub fn fail(
        &self,
        run_id: &str,
        stage: Stage,
        reason: &str,
        now: i64,
    ) -> Result<(), StageError> {
        // A stage that fails leaves no partial output: whatever it appended is rejected first (the
        // state change is checked first so an illegal `fail` touches nothing).
        let row = self.row(run_id, stage)?;
        next_status(row.status, Event::Fail).map_err(|e| e.at(stage))?;
        self.reject_facts(row.output_json.as_deref())?;
        self.apply(run_id, stage, Event::Fail, now, Some(reason))
    }

    /// Write more of a running stage's output. A stage that has to read its own earlier output
    /// (the code stage's model reads what the extractor found, once the validator has checked it)
    /// writes in steps: `append`, validate, `append`, then [`complete`](Self::complete). Every step
    /// is recorded in the write intent, so a crash, a failure, a rejection or an approval covers
    /// everything written so far. The same rules apply as for `complete`: facts must be `proposed`
    /// and stamped with this stage (R2), otherwise nothing of this batch is written and the stage
    /// fails as `invalid_output`.
    pub fn append(
        &self,
        run_id: &str,
        stage: Stage,
        output: &Batch,
        now: i64,
    ) -> Result<(), StageError> {
        let row = self.row(run_id, stage)?;
        if row.status != StageStatus::Running {
            return Err(StageError::NotRunning {
                stage,
                status: row.status,
            });
        }
        if let Err(reason) = check_output(stage, output) {
            self.reject_facts(row.output_json.as_deref())?;
            self.apply(
                run_id,
                stage,
                Event::Fail,
                now,
                Some(&format!("invalid_output: {reason}")),
            )?;
            return Err(StageError::BadOutput { reason });
        }
        let merged = serde_json::to_string(&Intent::merged(
            row.output_json.as_deref(),
            Intent::of(output),
        )?)
        .map_err(|e| StageError::Db {
            context: "write intent".into(),
            message: e.to_string(),
        })?;
        {
            let conn = self.conn()?;
            let changed = conn
                .execute(
                    "UPDATE stage_runs SET output_json = ?3 WHERE run_id = ?1 AND stage = ?2 AND status = 'running'",
                    params![run_id, stage_str(stage), merged],
                )
                .map_err(db("record write intent"))?;
            if changed != 1 {
                return Err(StageError::Db {
                    context: "record write intent".into(),
                    message: "the stage is no longer running".into(),
                });
            }
        }
        if let Err(e) = self.graph.upsert_batch(output) {
            let _ = self.reject_facts(Some(&merged));
            self.apply(
                run_id,
                stage,
                Event::Fail,
                now,
                Some(&format!("graph_write_failed: {e}")),
            )?;
            return Err(e.into());
        }
        Ok(())
    }

    /// Fail with [`StageError::Blocked`] unless the stage before `stage` is `approved` (R4). The
    /// first stage may always start. Call this before `start` where a person asks for a stage to run.
    pub fn ensure_can_start(&self, run_id: &str, stage: Stage) -> Result<(), StageError> {
        let Some(index) = ORDER.iter().position(|s| *s == stage) else {
            return Ok(());
        };
        let Some(previous) = index.checked_sub(1).map(|i| ORDER[i]) else {
            return Ok(());
        };
        if self.status(run_id, previous)?.status == StageStatus::Approved {
            Ok(())
        } else {
            Err(StageError::Blocked { stage, previous })
        }
    }

    /// `awaiting_approval` to `approved`.
    pub fn approve(&self, run_id: &str, stage: Stage, now: i64) -> Result<(), StageError> {
        self.apply(run_id, stage, Event::Approve, now, None)
    }

    /// `awaiting_approval` back to `pending`; the stage's facts are marked `rejected`.
    pub fn reject(&self, run_id: &str, stage: Stage, now: i64) -> Result<(), StageError> {
        self.reject_with(run_id, stage, now, &|_| Ok(()))
    }

    /// [`reject`](Self::reject), also running `extra` in the transaction that moves the stage.
    pub(crate) fn reject_with(
        &self,
        run_id: &str,
        stage: Stage,
        now: i64,
        extra: &dyn Fn(&rusqlite::Transaction<'_>) -> Result<(), StageError>,
    ) -> Result<(), StageError> {
        let row = self.row(run_id, stage)?;
        next_status(row.status, Event::Reject).map_err(|e| e.at(stage))?;
        // Facts first: if the process dies in between, the stage is still awaiting approval with
        // some facts already rejected, and rejecting again finishes the job.
        self.reject_facts(row.output_json.as_deref())?;
        self.apply_with(run_id, stage, Event::Reject, now, None, extra)
    }

    /// [`approve`](Self::approve), also running `extra` in the transaction that moves the stage.
    pub(crate) fn approve_with(
        &self,
        run_id: &str,
        stage: Stage,
        now: i64,
        extra: &dyn Fn(&rusqlite::Transaction<'_>) -> Result<(), StageError>,
    ) -> Result<(), StageError> {
        self.apply_with(run_id, stage, Event::Approve, now, None, extra)
    }

    /// The facts a stage wrote (or was about to write), from its recorded write intent.
    pub fn intent_keys(&self, run_id: &str, stage: Stage) -> Result<Vec<FactKey>, StageError> {
        let row = self.row(run_id, stage)?;
        let Some(text) = row.output_json else {
            return Ok(Vec::new());
        };
        let intent: Intent = serde_json::from_str(&text).map_err(|e| StageError::Db {
            context: "read write intent".into(),
            message: e.to_string(),
        })?;
        intent.keys()
    }

    /// Add facts to a stage that is awaiting approval, or replace ones it already lists (a person's
    /// decision, S5.3), without touching the rest of its output.
    ///
    /// The facts are listed in the stage's recorded output first and written second, so a crash in
    /// between leaves a listed fact that does not exist (approval refuses it, visibly) and every
    /// fact the stage already had is untouched, never lost. Facts must be `proposed` and stamped
    /// with this stage, as for any stage output (R2).
    pub fn extend_output(
        &self,
        run_id: &str,
        stage: Stage,
        output: &Batch,
    ) -> Result<(), StageError> {
        let row = self.row(run_id, stage)?;
        if row.status != StageStatus::AwaitingApproval {
            return Err(StageError::NotRunning {
                stage,
                status: row.status,
            });
        }
        check_output(stage, output).map_err(|reason| StageError::BadOutput { reason })?;
        let merged = serde_json::to_string(&Intent::merged(
            row.output_json.as_deref(),
            Intent::of(output),
        )?)
        .map_err(|e| StageError::Db {
            context: "write intent".into(),
            message: e.to_string(),
        })?;
        {
            let conn = self.conn()?;
            let changed = conn
                .execute(
                    "UPDATE stage_runs SET output_json = ?3 WHERE run_id = ?1 AND stage = ?2 AND status = 'awaiting_approval'",
                    params![run_id, stage_str(stage), merged],
                )
                .map_err(db("record extended output"))?;
            if changed != 1 {
                return Err(StageError::Db {
                    context: "record extended output".into(),
                    message: "the stage is no longer awaiting approval".into(),
                });
            }
        }
        if self.crashes_at(CrashPoint::BeforeExtendWrite) {
            return Err(StageError::Crashed(CrashPoint::BeforeExtendWrite));
        }
        self.graph.upsert_batch(output)?;
        Ok(())
    }

    /// Take facts out of a stage that is awaiting approval: they become `rejected` and the stage's
    /// recorded output no longer lists them, so the stage can still be approved without them. This
    /// is how a person removes one fact (a rule they know is wrong) without rejecting the stage.
    pub fn withdraw(&self, run_id: &str, stage: Stage, keys: &[FactKey]) -> Result<(), StageError> {
        let row = self.row(run_id, stage)?;
        if row.status != StageStatus::AwaitingApproval {
            return Err(StageError::NotRunning {
                stage,
                status: row.status,
            });
        }
        let Some(text) = row.output_json else {
            return Ok(());
        };
        let mut intent: Intent = serde_json::from_str(&text).map_err(|e| StageError::Db {
            context: "read write intent".into(),
            message: e.to_string(),
        })?;
        // Rejected first: a crash in between leaves a rejected fact the stage still lists, which
        // blocks approval visibly, never a live fact the stage forgot.
        for key in keys {
            match self.graph.set_status(key, Status::Rejected) {
                Ok(()) | Err(GraphError::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }
        intent.nodes.retain(|n| {
            !keys
                .iter()
                .any(|k| matches!(k, FactKey::Node(id) if id.as_str() == n))
        });
        intent.edges.retain(|e| {
            !keys.iter().any(|k| {
                matches!(k, FactKey::Edge(ek)
                    if ek.kind.as_str() == e.kind && ek.from.as_str() == e.from && ek.to.as_str() == e.to)
            })
        });
        let text = serde_json::to_string(&intent).map_err(|e| StageError::Db {
            context: "write intent".into(),
            message: e.to_string(),
        })?;
        let conn = self.conn()?;
        let changed = conn
            .execute(
                "UPDATE stage_runs SET output_json = ?3 WHERE run_id = ?1 AND stage = ?2 AND status = 'awaiting_approval'",
                params![run_id, stage_str(stage), text],
            )
            .map_err(db("record withdrawn facts"))?;
        if changed != 1 {
            return Err(StageError::Db {
                context: "record withdrawn facts".into(),
                message: "the stage is no longer awaiting approval".into(),
            });
        }
        Ok(())
    }

    /// The current status of a fact, or `None` if it does not exist.
    pub(crate) fn fact_status(&self, key: &FactKey) -> Result<Option<Status>, StageError> {
        Ok(match key {
            FactKey::Node(id) => self.graph.get_node(id)?.map(|n| n.status),
            FactKey::Edge(k) => self.graph.get_edge(k)?.map(|e| e.status),
        })
    }

    /// Mark facts `approved` (those still `proposed` or `verified`). Idempotent.
    pub(crate) fn approve_facts(&self, keys: &[FactKey]) -> Result<(), StageError> {
        for key in keys {
            if matches!(
                self.fact_status(key)?,
                Some(Status::Proposed | Status::Verified)
            ) {
                self.graph.set_status(key, Status::Approved)?;
            }
        }
        Ok(())
    }

    pub(crate) fn crash_point(&self, point: CrashPoint) -> bool {
        self.crashes_at(point)
    }

    fn reject_facts(&self, intent: Option<&str>) -> Result<(), StageError> {
        let Some(text) = intent else { return Ok(()) };
        let intent: Intent = serde_json::from_str(text).map_err(|e| StageError::Db {
            context: "read write intent".into(),
            message: e.to_string(),
        })?;
        for key in intent.keys()? {
            match self.graph.set_status(&key, Status::Rejected) {
                Ok(()) | Err(GraphError::NotFound { .. }) => {} // never written: nothing to reject
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Finish a `running` stage by writing its facts and moving it to `awaiting_approval`.
    ///
    /// The facts are written in one atomic batch. They must all be `proposed` and stamped with this
    /// stage (R2); otherwise nothing is written and the stage fails as `invalid_output`. If the
    /// graph write fails, nothing is kept and the stage fails as `graph_write_failed`.
    pub fn complete(
        &self,
        run_id: &str,
        stage: Stage,
        output: &Batch,
        now: i64,
    ) -> Result<(), StageError> {
        let row = self.row(run_id, stage)?;
        next_status(row.status, Event::Complete).map_err(|e| e.at(stage))?;

        if let Err(reason) = check_output(stage, output) {
            self.reject_facts(row.output_json.as_deref())?;
            self.apply(
                run_id,
                stage,
                Event::Fail,
                now,
                Some(&format!("invalid_output: {reason}")),
            )?;
            return Err(StageError::BadOutput { reason });
        }

        // Record what is about to be written, so a crash can be cleaned up.
        let intent = serde_json::to_string(&Intent::merged(
            row.output_json.as_deref(),
            Intent::of(output),
        )?)
        .map_err(|e| StageError::Db {
            context: "write intent".into(),
            message: e.to_string(),
        })?;
        {
            let conn = self.conn()?;
            let changed = conn.execute(
                "UPDATE stage_runs SET output_json = ?3 WHERE run_id = ?1 AND stage = ?2 AND status = 'running'",
                params![run_id, stage_str(stage), intent],
            )
            .map_err(db("record write intent"))?;
            if changed != 1 {
                return Err(StageError::Db {
                    context: "record write intent".into(),
                    message: "the stage is no longer running".into(),
                });
            }
        }
        if self.crashes_at(CrashPoint::BeforeGraphWrite) {
            return Err(StageError::Crashed(CrashPoint::BeforeGraphWrite));
        }

        if let Err(e) = self.graph.upsert_batch(output) {
            let _ = self.reject_facts(Some(&intent));
            self.apply(
                run_id,
                stage,
                Event::Fail,
                now,
                Some(&format!("graph_write_failed: {e}")),
            )?;
            return Err(e.into());
        }
        if self.crashes_at(CrashPoint::AfterGraphWrite) {
            return Err(StageError::Crashed(CrashPoint::AfterGraphWrite));
        }
        match self.apply(run_id, stage, Event::Complete, now, None) {
            Ok(()) => Ok(()),
            Err(e @ StageError::Db { .. }) => {
                // The facts are written but the stage could not be marked. Do not leave them live:
                // reject them and fail the stage. If even that cannot be done, `recover` does it at
                // the next start.
                let _ = self.reject_facts(Some(&intent));
                let _ = self.apply(
                    run_id,
                    stage,
                    Event::Fail,
                    now,
                    Some(&format!("db_write_failed: {e}")),
                );
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    /// Call once when the process starts. A stage still `running` then was interrupted: its facts
    /// (if any were written) are marked `rejected` and the stage becomes `failed` with the reason
    /// `interrupted`, ready to be started again.
    pub fn recover(&self, now: i64) -> Result<Vec<Recovered>, StageError> {
        let interrupted: Vec<(String, Stage, Option<String>)> = {
            let conn = self.conn()?;
            let mut stmt = conn
                .prepare(
                    "SELECT s.run_id, s.stage, s.output_json
                     FROM stage_runs s JOIN runs r ON r.id = s.run_id
                     WHERE s.status = 'running' AND (?1 IS NULL OR r.project_id = ?1)
                     ORDER BY s.run_id, s.stage",
                )
                .map_err(db("find interrupted stages"))?;
            let rows = stmt
                .query_map(params![self.project], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(db("find interrupted stages"))?;
            let mut out = Vec::new();
            for row in rows {
                let (run_id, stage, intent) = row.map_err(db("read interrupted stage"))?;
                let stage = parse_stage(&stage).ok_or_else(|| StageError::Db {
                    context: "read interrupted stage".into(),
                    message: format!("unknown stage `{stage}`"),
                })?;
                out.push((run_id, stage, intent));
            }
            out
        };
        let mut recovered = Vec::new();
        for (run_id, stage, intent) in interrupted {
            self.reject_facts(intent.as_deref())?;
            self.apply(&run_id, stage, Event::Fail, now, Some("interrupted"))?;
            recovered.push(Recovered { run_id, stage });
        }
        self.finish_approvals()?;
        Ok(recovered)
    }

    /// A stage marked `approved` whose facts were not all approved yet means the process died
    /// between the two steps of an approval. Finish it, so the approved stage's facts become
    /// readable to later stages (R4). Safe to repeat.
    fn finish_approvals(&self) -> Result<(), StageError> {
        let intents: Vec<String> = {
            let conn = self.conn()?;
            let mut stmt = conn
                .prepare(
                    "SELECT s.output_json
                     FROM stage_runs s JOIN runs r ON r.id = s.run_id
                     WHERE s.status = 'approved' AND s.output_json IS NOT NULL
                       AND (?1 IS NULL OR r.project_id = ?1)",
                )
                .map_err(db("find approved stages"))?;
            let rows = stmt
                .query_map(params![self.project], |r| r.get::<_, String>(0))
                .map_err(db("find approved stages"))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db("read approved stage"))?);
            }
            out
        };
        for text in intents {
            let intent: Intent = serde_json::from_str(&text).map_err(|e| StageError::Db {
                context: "read write intent".into(),
                message: e.to_string(),
            })?;
            self.approve_facts(&intent.keys()?)?;
        }
        Ok(())
    }
}

/// R2: stage output is `proposed`, and belongs to the stage that wrote it.
fn check_output(stage: Stage, output: &Batch) -> Result<(), String> {
    let name = stage_str(stage);
    let facts = output
        .nodes
        .iter()
        .map(|n| (format!("node {}", n.id.as_str()), n.status, &n.body))
        .chain(
            output
                .edges
                .iter()
                .map(|e| (format!("edge {}", e.key()), e.status, &e.body)),
        );
    for (what, status, body) in facts {
        if status != Status::Proposed || body["envelope"]["status"] != "proposed" {
            return Err(format!(
                "{what} is not `proposed`; only the validator may verify a fact (R2)"
            ));
        }
        if body["envelope"]["stage"] != name.as_str() {
            return Err(format!(
                "{what} is stamped with stage {} but was written by stage {name}",
                body["envelope"]["stage"]
            ));
        }
    }
    Ok(())
}
