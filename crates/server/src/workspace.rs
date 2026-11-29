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

use graph::{DEFAULT_STORE_FILE, DefaultStore};
use pipeline::gate::Gate;
use pipeline::stage::{Recovered, StageEngine};
use pipeline::store::{StoreFiles, open};
use rusqlite::{Connection, OptionalExtension, params};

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
        Ok(Self {
            dir: dir.to_path_buf(),
            db_path,
            lookup: Mutex::new(lookup),
            gates: Mutex::new(HashMap::new()),
            repos: Mutex::new(HashMap::new()),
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
        Ok(Self::lock(&self.repos)?.get(project_id).cloned())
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
