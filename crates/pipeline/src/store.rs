//! Operational store (S0.4): the SQLite file that holds everything that is not a graph fact
//! (R17): projects, runs, stage runs, approvals, model calls, spans, SLI buckets, simulations,
//! conflicts and the audit log.
//!
//! Schema changes are versioned migrations tracked in `PRAGMA user_version`. Before any
//! migration is applied to an existing database, the database file and the graph file are copied
//! to timestamped backups.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;

/// One schema change. Versions are consecutive from 1.
#[derive(Debug, Clone)]
pub struct Migration {
    pub version: u32,
    pub name: &'static str,
    pub sql: &'static str,
}

/// Every migration, oldest first.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "core",
        sql: include_str!("../migrations/0001_core.sql"),
    },
    Migration {
        version: 2,
        name: "telemetry",
        sql: include_str!("../migrations/0002_telemetry.sql"),
    },
    Migration {
        version: 3,
        name: "cost_cap",
        sql: include_str!("../migrations/0003_cost_cap.sql"),
    },
    Migration {
        version: 4,
        name: "span_links",
        sql: include_str!("../migrations/0004_span_links.sql"),
    },
    Migration {
        version: 5,
        name: "simulation_report",
        sql: include_str!("../migrations/0005_simulation_report.sql"),
    },
    Migration {
        version: 6,
        name: "settings",
        sql: include_str!("../migrations/0006_settings.sql"),
    },
    Migration {
        version: 7,
        name: "slos",
        sql: include_str!("../migrations/0007_slos.sql"),
    },
    Migration {
        version: 8,
        name: "slo_policy_approvals",
        sql: include_str!("../migrations/0008_slo_policy_approvals.sql"),
    },
];

/// The schema version this binary writes.
pub fn latest_version() -> u32 {
    MIGRATIONS.last().map_or(0, |m| m.version)
}

#[derive(Debug, Clone, PartialEq)]
pub enum StoreError {
    /// SQLite failed outside a migration.
    Sqlite { context: String, message: String },
    /// A file operation (backup) failed.
    Io { context: String, message: String },
    /// A migration failed; it was rolled back and the database is at the previous version.
    Migration {
        version: u32,
        name: String,
        message: String,
    },
    /// The database was written by a newer binary; migrations only go forward.
    NewerThanBinary {
        db_version: u32,
        binary_version: u32,
    },
    /// The migration list is not consecutive from 1.
    BadMigrationList { message: String },
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite { context, message } => {
                write!(f, "operational store: {context}: {message}")
            }
            Self::Io { context, message } => write!(f, "operational store: {context}: {message}"),
            Self::Migration {
                version,
                name,
                message,
            } => write!(
                f,
                "operational store: migration {version} ({name}) failed and was rolled back: {message}"
            ),
            Self::NewerThanBinary {
                db_version,
                binary_version,
            } => write!(
                f,
                "operational store: database is at schema version {db_version} but this binary only \
                 knows up to {binary_version}; use the newer binary or restore a backup"
            ),
            Self::BadMigrationList { message } => write!(f, "operational store: {message}"),
        }
    }
}

impl std::error::Error for StoreError {}

fn sqlite(context: &str) -> impl Fn(rusqlite::Error) -> StoreError + '_ {
    move |e| StoreError::Sqlite {
        context: context.into(),
        message: e.to_string(),
    }
}

fn io(context: String) -> impl FnOnce(std::io::Error) -> StoreError {
    move |e| StoreError::Io {
        context,
        message: e.to_string(),
    }
}

fn schema_version(conn: &Connection) -> Result<u32, StoreError> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(sqlite("read schema version"))
}

/// Bring `conn` up to the last of `migrations`, each in its own transaction. A failing migration
/// is rolled back and leaves the version unchanged.
pub fn migrate(conn: &mut Connection, migrations: &[Migration]) -> Result<(), StoreError> {
    for (i, m) in migrations.iter().enumerate() {
        if m.version as usize != i + 1 {
            return Err(StoreError::BadMigrationList {
                message: format!(
                    "migration `{}` has version {} but is number {} in the list",
                    m.name,
                    m.version,
                    i + 1
                ),
            });
        }
    }
    let binary_version = migrations.last().map_or(0, |m| m.version);
    let current = schema_version(conn)?;
    if current > binary_version {
        return Err(StoreError::NewerThanBinary {
            db_version: current,
            binary_version,
        });
    }
    for m in migrations.iter().filter(|m| m.version > current) {
        let failed = |e: rusqlite::Error| StoreError::Migration {
            version: m.version,
            name: m.name.into(),
            message: e.to_string(),
        };
        let tx = conn.transaction().map_err(failed)?;
        tx.execute_batch(m.sql).map_err(failed)?;
        tx.execute_batch(&format!("PRAGMA user_version = {}", m.version))
            .map_err(failed)?;
        tx.commit().map_err(failed)?;
    }
    Ok(())
}

/// The files that make up one project's stored state.
#[derive(Debug, Clone, Copy)]
pub struct StoreFiles<'a> {
    /// The operational SQLite file.
    pub db: &'a Path,
    /// The graph file (a single file, such as `graph.rl`), if the project has one yet.
    pub graph: Option<&'a Path>,
    /// Where backups are written; created when first needed.
    pub backup_dir: &'a Path,
}

/// `YYYYMMDDTHHMMSSZ` in UTC for a unix time in seconds. Sorts chronologically.
pub fn backup_stamp(unix_seconds: i64) -> String {
    let days = unix_seconds.div_euclid(86_400);
    let secs = unix_seconds.rem_euclid(86_400);
    // Civil-from-days (proleptic Gregorian), after H. Hinnant.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        secs / 3_600,
        secs % 3_600 / 60,
        secs % 60
    )
}

fn backup_path(dir: &Path, original: &Path, stamp: &str, from_version: u32) -> PathBuf {
    let stem = original
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("store");
    let ext = original
        .extension()
        .and_then(|e| e.to_str())
        .map_or(String::new(), |e| format!(".{e}"));
    dir.join(format!("{stem}-{stamp}-v{from_version}{ext}"))
}

fn copy_to_backup(src: &Path, dest: &Path) -> Result<(), StoreError> {
    if dest.exists() {
        return Err(StoreError::Io {
            context: format!("back up {}", src.display()),
            message: format!("{} already exists", dest.display()),
        });
    }
    fs::copy(src, dest).map(|_| ()).map_err(io(format!(
        "copy {} to {}",
        src.display(),
        dest.display()
    )))
}

/// Open the operational database, migrating it if needed. `stamp` names any backup made.
///
/// If the database file already exists and migrations are pending, the database and the graph
/// file are first copied into `backup_dir`. Nothing is copied for a new database or one that is
/// already current. A database written by a newer binary is refused by `migrate` without being copied.
pub fn open_with(
    files: &StoreFiles<'_>,
    migrations: &[Migration],
    stamp: &str,
) -> Result<Connection, StoreError> {
    let target = migrations.last().map_or(0, |m| m.version);
    if files.db.is_file() {
        let existing =
            Connection::open(files.db).map_err(sqlite(&format!("open {}", files.db.display())))?;
        let current = schema_version(&existing)?;
        drop(existing);
        if current < target {
            fs::create_dir_all(files.backup_dir)
                .map_err(io(format!("create {}", files.backup_dir.display())))?;
            copy_to_backup(
                files.db,
                &backup_path(files.backup_dir, files.db, stamp, current),
            )?;
            if let Some(graph) = files.graph.filter(|g| g.exists()) {
                if !graph.is_file() {
                    return Err(StoreError::Io {
                        context: format!("back up {}", graph.display()),
                        message: "the graph store must be a single file".into(),
                    });
                }
                copy_to_backup(graph, &backup_path(files.backup_dir, graph, stamp, current))?;
            }
        }
    }
    let mut conn =
        Connection::open(files.db).map_err(sqlite(&format!("open {}", files.db.display())))?;
    conn.execute_batch("PRAGMA foreign_keys = ON")
        .map_err(sqlite("enable foreign keys"))?;
    // Several connections share one file (one per project engine): wait for a lock instead of
    // failing at once.
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(sqlite("set the busy timeout"))?;
    migrate(&mut conn, migrations)?;
    Ok(conn)
}

/// [`open_with`] using this binary's migrations and the current time for the backup name.
pub fn open(files: &StoreFiles<'_>) -> Result<Connection, StoreError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    open_with(files, MIGRATIONS, &backup_stamp(now))
}
