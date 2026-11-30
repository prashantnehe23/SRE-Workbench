//! Where a project's data lives, and how the server reaches it.
//!
//! One operational database holds every project's runs, approvals and audit log; each project has
//! its own graph file, because graph ids are not scoped to a project (R17). The data directory is
//! `WORKBENCH_DATA_DIR` (default `./workbench-data`):
//!
//! ```text
//! <data dir>/workbench.db
//! <data dir>/projects/<project id>/graph.rl
//! ```
//!
//! A project id comes from a URL, so it is checked before it can touch the file system: it must
//! name a project already in the database, and use only letters, digits, `-` and `_`.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::models::Models;
use graph::{DEFAULT_STORE_FILE, DefaultStore};
use pipeline::gate::Gate;
use pipeline::stage::{Recovered, StageEngine};
use pipeline::store::{StoreFiles, open};
use rusqlite::{Connection, OptionalExtension, params};
use sre_core::Id;

#[derive(Debug)]
pub enum WorkspaceError {
    NoSuchProject(String),
    NoRun(String),
    Failed { context: String, message: String },
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchProject(id) => write!(f, "project `{id}` does not exist"),
            Self::NoRun(id) => write!(f, "project `{id}` has no run yet"),
            Self::Failed { context, message } => write!(f, "workspace: {context}: {message}"),
        }
    }
}

impl std::error::Error for WorkspaceError {}

fn failed(context: &str, e: impl fmt::Display) -> WorkspaceError {
    WorkspaceError::Failed {
        context: context.into(),
        message: e.to_string(),
    }
}

/// An unresolved disagreement between sources, as stored in `conflicts` (R5). The two facts are
/// written `edge:KIND|from|to` or `node:<id>`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConflictRow {
    pub id: String,
    pub winning_fact: String,
    pub losing_fact: String,
    pub reason: String,
}

/// A project as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub created_at: i64,
}

/// What the HTTP handlers need from the stored data: the gate of a project and its current run,
/// its graph, and its open conflicts.
pub trait Workspace: Send + Sync {
    fn project_gate(&self, project_id: &str) -> Result<(Arc<Gate>, String), WorkspaceError>;

    /// The project's graph store.
    fn project_graph(&self, project_id: &str)
    -> Result<Arc<dyn graph::GraphStore>, WorkspaceError>;

    /// The project's conflicts that nobody has resolved yet.
    fn project_conflicts(&self, project_id: &str) -> Result<Vec<ConflictRow>, WorkspaceError>;

    /// The local git checkout the project's code facts cite, if one has been registered. Edits to
    /// rules are checked against it (R2); without it they stay `proposed`.
    fn project_repo(&self, _project_id: &str) -> Result<Option<PathBuf>, WorkspaceError> {
        Ok(None)
    }

    /// A connection to the project's operational database, where its spans are (read by the
    /// service view). `None` for a workspace that keeps none.
    fn project_spans(&self, _project_id: &str) -> Result<Option<Connection>, WorkspaceError> {
        Ok(None)
    }

    /// The model the server can ask, or `None` when no provider is configured.
    fn models(&self) -> Option<Arc<dyn Models>> {
        None
    }

    /// Model settings (keys, catalogue, per-project choice), or `None` for a workspace without them.
    fn settings(&self) -> Option<Arc<crate::settings::SettingsService>> {
        None
    }

    fn list_projects(&self) -> Result<Vec<ProjectRow>, WorkspaceError> {
        Ok(Vec::new())
    }

    fn get_project(&self, project_id: &str) -> Result<ProjectRow, WorkspaceError> {
        Err(WorkspaceError::NoSuchProject(project_id.to_owned()))
    }

    fn create_project(&self, _name: &str, _now: i64) -> Result<ProjectRow, WorkspaceError> {
        Err(failed("create a project", "this workspace has no storage"))
    }

    /// The project's gate, its current run and the run's journey id, starting a run if the project
    /// has none yet (stage 1 is the first thing a project does).
    fn project_gate_for_journey(
        &self,
        project_id: &str,
        _now: i64,
    ) -> Result<(Arc<Gate>, String, Id), WorkspaceError> {
        Err(WorkspaceError::NoSuchProject(project_id.to_owned()))
    }
}

/// A workspace with no projects: every project id is unknown.
pub struct EmptyWorkspace;

impl Workspace for EmptyWorkspace {
    fn project_gate(&self, project_id: &str) -> Result<(Arc<Gate>, String), WorkspaceError> {
        Err(WorkspaceError::NoSuchProject(project_id.to_owned()))
    }

    fn project_graph(
        &self,
        project_id: &str,
    ) -> Result<Arc<dyn graph::GraphStore>, WorkspaceError> {
        Err(WorkspaceError::NoSuchProject(project_id.to_owned()))
    }

    fn project_conflicts(&self, project_id: &str) -> Result<Vec<ConflictRow>, WorkspaceError> {
        Err(WorkspaceError::NoSuchProject(project_id.to_owned()))
    }
}

/// Projects stored on disk under a data directory.
pub struct FsWorkspace {
    dir: PathBuf,
    db_path: PathBuf,
    lookup: Mutex<Connection>,
    gates: Mutex<HashMap<String, Arc<Gate>>>,
    repos: Mutex<HashMap<String, PathBuf>>,
    models: Mutex<Option<Arc<dyn Models>>>,
    settings: Mutex<Option<Arc<crate::settings::SettingsService>>>,
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl FsWorkspace {
    /// Open (creating if needed) the workspace in `dir`, migrating its database.
    pub fn open(dir: &Path) -> Result<Self, WorkspaceError> {
        std::fs::create_dir_all(dir).map_err(|e| failed("create the data directory", e))?;
        let db_path = dir.join("workbench.db");
        let backups = dir.join("backups");
        let lookup = open(&StoreFiles {
            db: &db_path,
            graph: None,
            backup_dir: &backups,
        })
        .map_err(|e| failed("open the database", e))?;
        // A simulation left `running` by a process that has since stopped will never finish.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        pipeline::baseline::fail_interrupted(&lookup, now_ms)
            .map_err(|e| failed("mark interrupted simulations", e))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            db_path,
            lookup: Mutex::new(lookup),
            gates: Mutex::new(HashMap::new()),
            repos: Mutex::new(HashMap::new()),
            models: Mutex::new(None),
            settings: Mutex::new(None),
        })
    }

    /// Register the git checkout a project's code facts cite, so edits to rules can be verified
    /// against it. Nothing calls this from `main` yet: there is no project-setup flow (a later
    /// story); tests call it directly.
    pub fn set_repo(&self, project_id: &str, repo: PathBuf) -> Result<(), WorkspaceError> {
        if !is_safe_id(project_id) || !self.project_exists(project_id)? {
            return Err(WorkspaceError::NoSuchProject(project_id.to_owned()));
        }
        Self::lock(&self.repos)?.insert(project_id.to_owned(), repo);
        Ok(())
    }

    /// Say which model the server asks (`main` passes [`EnvModels`](crate::models::EnvModels)).
    pub fn set_models(&self, models: Arc<dyn Models>) -> Result<(), WorkspaceError> {
        *Self::lock(&self.models)? = Some(models);
        Ok(())
    }

    /// Say where model settings are read and written.
    pub fn set_settings(
        &self,
        settings: Arc<crate::settings::SettingsService>,
    ) -> Result<(), WorkspaceError> {
        *Self::lock(&self.settings)? = Some(settings);
        Ok(())
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn lock<T>(m: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, WorkspaceError> {
        m.lock().map_err(|_| failed("lock", "mutex poisoned"))
    }

    fn project_exists(&self, id: &str) -> Result<bool, WorkspaceError> {
        let conn = Self::lock(&self.lookup)?;
        let found = conn
            .query_row("SELECT 1 FROM projects WHERE id = ?1", params![id], |_| {
                Ok(())
            })
            .optional()
            .map_err(|e| failed("look up the project", e))?;
        Ok(found.is_some())
    }

    /// The gate for a project, opening its graph file the first time.
    pub fn project_gate_without_run(&self, project_id: &str) -> Result<Arc<Gate>, WorkspaceError> {
        // Order matters: nothing from the URL touches the file system until it is a known project.
        if !is_safe_id(project_id) || !self.project_exists(project_id)? {
            return Err(WorkspaceError::NoSuchProject(project_id.to_owned()));
        }
        let mut gates = Self::lock(&self.gates)?;
        if let Some(gate) = gates.get(project_id) {
            return Ok(gate.clone());
        }
        let folder = self.dir.join("projects").join(project_id);
        std::fs::create_dir_all(&folder).map_err(|e| failed("create the project folder", e))?;
        let graph = DefaultStore::open(&folder.join(DEFAULT_STORE_FILE))
            .map_err(|e| failed("open the project graph", e))?;
        let backups = self.dir.join("backups");
        let conn = open(&StoreFiles {
            db: &self.db_path,
            graph: None,
            backup_dir: &backups,
        })
        .map_err(|e| failed("open the database", e))?;
        let gate = Arc::new(Gate::new(Arc::new(
            StageEngine::new(conn, Arc::new(graph)).with_project(project_id),
        )));
        gates.insert(project_id.to_owned(), gate.clone());
        Ok(gate)
    }

    fn current_run(&self, project_id: &str) -> Result<String, WorkspaceError> {
        let conn = Self::lock(&self.lookup)?;
        conn.query_row(
            "SELECT id FROM runs WHERE project_id = ?1 ORDER BY started_at DESC, id DESC LIMIT 1",
            params![project_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| failed("find the current run", e))?
        .ok_or_else(|| WorkspaceError::NoRun(project_id.to_owned()))
    }

    /// Call once at startup, before listening: every stage left `running` by a crash is failed and
    /// every interrupted approval is finished (see `StageEngine::recover`).
    pub fn recover_all(&self, now: i64) -> Result<Vec<(String, Recovered)>, WorkspaceError> {
        let ids: Vec<String> = {
            let conn = Self::lock(&self.lookup)?;
            let mut stmt = conn
                .prepare("SELECT id FROM projects ORDER BY id")
                .map_err(|e| failed("list projects", e))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| failed("list projects", e))?;
            rows.collect::<Result<_, _>>()
                .map_err(|e| failed("list projects", e))?
        };
        let mut out = Vec::new();
        for id in ids {
            if !is_safe_id(&id) {
                continue; // not a project this workspace can open
            }
            let gate = self.project_gate_without_run(&id)?;
            for r in gate
                .engine()
                .recover(now)
                .map_err(|e| failed("recover stages", e))?
            {
                out.push((id.clone(), r));
            }
        }
        Ok(out)
    }
}

impl Workspace for FsWorkspace {
    fn project_spans(&self, project_id: &str) -> Result<Option<Connection>, WorkspaceError> {
        if !is_safe_id(project_id) || !self.project_exists(project_id)? {
            return Err(WorkspaceError::NoSuchProject(project_id.to_owned()));
        }
        Connection::open(&self.db_path)
            .map(Some)
            .map_err(|e| failed("open the span store", e))
    }

    fn models(&self) -> Option<Arc<dyn Models>> {
        self.models.lock().ok().and_then(|m| m.clone())
    }

    fn settings(&self) -> Option<Arc<crate::settings::SettingsService>> {
        self.settings.lock().ok().and_then(|s| s.clone())
    }

    fn list_projects(&self) -> Result<Vec<ProjectRow>, WorkspaceError> {
        let conn = Self::lock(&self.lookup)?;
        let mut stmt = conn
            .prepare("SELECT id, name, created_at FROM projects ORDER BY created_at, id")
            .map_err(|e| failed("list projects", e))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ProjectRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    created_at: r.get(2)?,
                })
            })
            .map_err(|e| failed("list projects", e))?;
        rows.collect::<Result<_, _>>()
            .map_err(|e| failed("list projects", e))
    }

    fn get_project(&self, project_id: &str) -> Result<ProjectRow, WorkspaceError> {
        let conn = Self::lock(&self.lookup)?;
        conn.query_row(
            "SELECT id, name, created_at FROM projects WHERE id = ?1",
            params![project_id],
            |r| {
                Ok(ProjectRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    created_at: r.get(2)?,
                })
            },
        )
        .optional()
        .map_err(|e| failed("look up the project", e))?
        .ok_or_else(|| WorkspaceError::NoSuchProject(project_id.to_owned()))
    }

    fn create_project(&self, name: &str, now: i64) -> Result<ProjectRow, WorkspaceError> {
        let conn = Self::lock(&self.lookup)?;
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))
            .map_err(|e| failed("count projects", e))?;
        // `p1`, `p2`, ...: the first free number.
        let mut k = n + 1;
        loop {
            let id = format!("p{k}");
            let done = conn.execute(
                "INSERT OR IGNORE INTO projects (id, name, created_at) VALUES (?1, ?2, ?3)",
                params![id, name, now],
            );
            match done {
                Ok(1) => {
                    return Ok(ProjectRow {
                        id,
                        name: name.to_owned(),
                        created_at: now,
                    });
                }
                Ok(_) => k += 1,
                Err(e) => return Err(failed("create the project", e)),
            }
        }
    }

    fn project_gate_for_journey(
        &self,
        project_id: &str,
        now: i64,
    ) -> Result<(Arc<Gate>, String, Id), WorkspaceError> {
        let gate = self.project_gate_without_run(project_id)?;
        let run = match self.current_run(project_id) {
            Ok(run) => run,
            Err(WorkspaceError::NoRun(_)) => {
                let run = format!("{project_id}-run1");
                let journey = format!("journey:{project_id}");
                gate.engine()
                    .create_run(&run, project_id, &journey, now)
                    .map_err(|e| failed("start the first run", e))?;
                run
            }
            Err(e) => return Err(e),
        };
        let journey = {
            let conn = Self::lock(&self.lookup)?;
            conn.query_row(
                "SELECT journey_id FROM runs WHERE id = ?1",
                params![run],
                |r| r.get::<_, String>(0),
            )
            .map_err(|e| failed("read the run's journey", e))?
        };
        let journey = Id::new(journey).map_err(|e| failed("the run's journey id", e))?;
        Ok((gate, run, journey))
    }

    fn project_gate(&self, project_id: &str) -> Result<(Arc<Gate>, String), WorkspaceError> {
        let gate = self.project_gate_without_run(project_id)?;
        let run = self.current_run(project_id)?;
        Ok((gate, run))
    }

    fn project_graph(
        &self,
        project_id: &str,
    ) -> Result<Arc<dyn graph::GraphStore>, WorkspaceError> {
        Ok(self
            .project_gate_without_run(project_id)?
            .engine()
            .graph()
            .clone())
    }

    fn project_repo(&self, project_id: &str) -> Result<Option<PathBuf>, WorkspaceError> {
        if !is_safe_id(project_id) || !self.project_exists(project_id)? {
            return Err(WorkspaceError::NoSuchProject(project_id.to_owned()));
        }
        // A registered checkout first; else `WORKBENCH_REPO`, the one local checkout the demo build
        // reads (until X1 designs how a project registers its repository).
        Ok(Self::lock(&self.repos)?
            .get(project_id)
            .cloned()
            .or_else(|| std::env::var_os("WORKBENCH_REPO").map(PathBuf::from)))
    }

    fn project_conflicts(&self, project_id: &str) -> Result<Vec<ConflictRow>, WorkspaceError> {
        // Same rule as the gate: nothing from the URL is used until it is a known project.
        if !is_safe_id(project_id) || !self.project_exists(project_id)? {
            return Err(WorkspaceError::NoSuchProject(project_id.to_owned()));
        }
        let conn = Self::lock(&self.lookup)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, winning_fact, losing_fact, reason FROM conflicts \
                 WHERE project_id = ?1 AND resolved_at IS NULL ORDER BY id",
            )
            .map_err(|e| failed("list conflicts", e))?;
        let rows = stmt
            .query_map(params![project_id], |r| {
                Ok(ConflictRow {
                    id: r.get(0)?,
                    winning_fact: r.get(1)?,
                    losing_fact: r.get(2)?,
                    reason: r.get(3)?,
                })
            })
            .map_err(|e| failed("list conflicts", e))?;
        rows.collect::<Result<_, _>>()
            .map_err(|e| failed("list conflicts", e))
    }
}
