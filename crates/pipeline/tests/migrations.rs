//! S0.4: versioned migrations and backup-before-migrate for the operational store (R17).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;

use pipeline::store::{
    MIGRATIONS, Migration, StoreError, StoreFiles, backup_stamp, latest_version, migrate, open_with,
};
use rusqlite::Connection;

const TABLES: [&str; 10] = [
    "projects",
    "runs",
    "stage_runs",
    "approvals",
    "llm_calls",
    "spans",
    "sli_buckets",
    "simulations",
    "conflicts",
    "audit_log",
];

fn version(conn: &Connection) -> u32 {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

/// Every table and index with its SQL, sorted: a fingerprint of the schema.
fn schema(conn: &Connection) -> Vec<(String, String)> {
    let mut stmt = conn
        .prepare("SELECT name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn columns(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .unwrap();
    stmt.query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn files<'a>(dir: &'a Path, graph: Option<&'a Path>) -> StoreFiles<'a> {
    StoreFiles {
        db: Box::leak(Box::new(dir.join("workbench.db"))),
        graph,
        backup_dir: Box::leak(Box::new(dir.join("backups"))),
    }
}

#[test]
fn all_migrations_apply_to_an_empty_database() {
    let mut conn = Connection::open_in_memory().unwrap();
    assert_eq!(version(&conn), 0);
    migrate(&mut conn, MIGRATIONS).unwrap();
    assert_eq!(version(&conn), latest_version());
    assert!(
        latest_version() >= 2,
        "need a previous version to migrate from"
    );
    for table in TABLES {
        assert!(!columns(&conn, table).is_empty(), "table `{table}` missing");
    }
}

#[test]
fn llm_calls_records_every_r14_field() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn, MIGRATIONS).unwrap();
    let cols = columns(&conn, "llm_calls");
    for want in [
        "provider",
        "model",
        "stage",
        "run_id",
        "input_tokens",
        "output_tokens",
        "latency_ms",
        "cost_usd",
        "outcome",
    ] {
        assert!(cols.iter().any(|c| c == want), "llm_calls lacks `{want}`");
    }
}

#[test]
fn migrating_from_every_previous_version_matches_a_fresh_database() {
    let mut fresh = Connection::open_in_memory().unwrap();
    migrate(&mut fresh, MIGRATIONS).unwrap();
    for from in 0..latest_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &MIGRATIONS[..from as usize]).unwrap();
        assert_eq!(version(&conn), from);
        if from >= 1 {
            conn.execute(
                "INSERT INTO projects (id, name, created_at) VALUES ('p1', 'demo', 1)",
                [],
            )
            .unwrap();
        }
        migrate(&mut conn, MIGRATIONS).unwrap();
        assert_eq!(version(&conn), latest_version(), "from v{from}");
        assert_eq!(
            schema(&conn),
            schema(&fresh),
            "schema differs when migrated from v{from}"
        );
        if from >= 1 {
            let name: String = conn
                .query_row("SELECT name FROM projects WHERE id = 'p1'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(name, "demo", "existing data lost migrating from v{from}");
        }
    }
}

#[test]
fn migrating_twice_changes_nothing() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn, MIGRATIONS).unwrap();
    let before = schema(&conn);
    migrate(&mut conn, MIGRATIONS).unwrap();
    assert_eq!(schema(&conn), before);
}

#[test]
fn constraints_protect_the_rules_that_live_in_sqlite() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn, MIGRATIONS).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    // Spans are de-duplicated on trace id + span id (S3.2).
    let span =
        "INSERT INTO spans (trace_id, span_id, service, name, kind, start_unix_nano, end_unix_nano)
                VALUES ('t', 's', 'checkout', 'charge', 'client', 1, 2)";
    conn.execute(span, []).unwrap();
    assert!(conn.execute(span, []).is_err(), "duplicate span accepted");
    // R8: every SLI bucket says whether it is synthetic or observed.
    let bucket = |origin: &str| {
        conn.execute(
            "INSERT INTO sli_buckets (sli_id, source, bucket_start, good, valid, origin)
             VALUES ('sli', 'sim1', 0, 1, 1, ?1)",
            [origin],
        )
    };
    assert!(bucket("invented").is_err(), "unknown origin accepted");
    assert!(bucket("synthetic").is_ok());
    // A run needs a project.
    assert!(
        conn.execute(
            "INSERT INTO runs (id, project_id, journey_id, status, started_at)
             VALUES ('r', 'nope', 'j', 'running', 1)",
            []
        )
        .is_err(),
        "run without project accepted"
    );
}

#[test]
fn backup_stamp_is_utc_and_sortable() {
    assert_eq!(backup_stamp(0), "19700101T000000Z");
    assert_eq!(backup_stamp(951_782_400), "20000229T000000Z"); // leap day
    assert_eq!(backup_stamp(951_782_400 + 3_661), "20000229T010101Z");
}

#[test]
fn existing_database_and_graph_file_are_backed_up_before_migrating() {
    let dir = tempfile::tempdir().unwrap();
    let graph = dir.path().join("graph.rl");
    fs::write(&graph, b"graph bytes").unwrap();
    let f = files(dir.path(), Some(&graph));
    // Create a database at v1 holding some data.
    {
        let mut conn = Connection::open(f.db).unwrap();
        migrate(&mut conn, &MIGRATIONS[..1]).unwrap();
        conn.execute(
            "INSERT INTO projects (id, name, created_at) VALUES ('p1', 'demo', 1)",
            [],
        )
        .unwrap();
    }
    let db_before = fs::read(f.db).unwrap();

    let conn = open_with(&f, MIGRATIONS, "20261128T170000Z").unwrap();
    assert_eq!(version(&conn), latest_version());

    let backup_db = f.backup_dir.join("workbench-20261128T170000Z-v1.db");
    let backup_graph = f.backup_dir.join("graph-20261128T170000Z-v1.rl");
    assert_eq!(
        fs::read(&backup_db).unwrap(),
        db_before,
        "db backup differs from original"
    );
    assert_eq!(fs::read(&backup_graph).unwrap(), b"graph bytes");
    // The backup is itself a usable database at the old version.
    assert_eq!(version(&Connection::open(&backup_db).unwrap()), 1);
}

#[test]
fn no_backup_when_nothing_to_migrate_or_nothing_to_copy() {
    let dir = tempfile::tempdir().unwrap();
    let f = files(dir.path(), None);
    // Brand new database: nothing exists to copy.
    drop(open_with(&f, MIGRATIONS, "20261128T170000Z").unwrap());
    assert!(!f.backup_dir.exists(), "backup made for a new database");
    // Already up to date: no migration, no backup.
    drop(open_with(&f, MIGRATIONS, "20261128T170001Z").unwrap());
    assert!(
        !f.backup_dir.exists(),
        "backup made with nothing to migrate"
    );
}

#[test]
fn a_failing_migration_rolls_back_and_keeps_the_old_version() {
    let dir = tempfile::tempdir().unwrap();
    let f = files(dir.path(), None);
    drop(open_with(&f, &MIGRATIONS[..1], "20261128T170000Z").unwrap());
    let broken = [
        MIGRATIONS[0].clone(),
        Migration {
            version: 2,
            name: "broken",
            sql: "CREATE TABLE half_done (id INTEGER); THIS IS NOT SQL;",
        },
    ];
    let err = open_with(&f, &broken, "20261128T170002Z").unwrap_err();
    assert!(
        matches!(err, StoreError::Migration { version: 2, .. }),
        "{err}"
    );
    assert!(
        err.to_string().contains("broken"),
        "error lacks the migration name: {err}"
    );
    let conn = Connection::open(f.db).unwrap();
    assert_eq!(version(&conn), 1);
    assert!(
        columns(&conn, "half_done").is_empty(),
        "partial migration was kept"
    );
    // The pre-migration backup exists.
    assert!(
        f.backup_dir
            .join("workbench-20261128T170002Z-v1.db")
            .exists()
    );
}

#[test]
fn a_database_from_a_newer_binary_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let f = files(dir.path(), None);
    {
        let conn = Connection::open(f.db).unwrap();
        conn.execute_batch(&format!("PRAGMA user_version = {}", latest_version() + 1))
            .unwrap();
    }
    let err = open_with(&f, MIGRATIONS, "20261128T170000Z").unwrap_err();
    assert!(matches!(err, StoreError::NewerThanBinary { .. }), "{err}");
    assert!(!f.backup_dir.exists());
}

#[test]
fn simulations_are_always_synthetic() {
    // R8: simulation output is labelled synthetic and cannot be stored as anything else.
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn, MIGRATIONS).unwrap();
    conn.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('p', 'demo', 1)",
        [],
    )
    .unwrap();
    let insert = |origin: &str| {
        conn.execute(
            "INSERT INTO simulations (id, project_id, sli_id, config_json, status, origin, started_at)
             VALUES (?1, 'p', 'sli', '{}', 'done', ?2, 1)",
            [origin, origin],
        )
    };
    assert!(
        insert("observed").is_err(),
        "non-synthetic simulation accepted"
    );
    assert!(insert("synthetic").is_ok());
    // And the default, when origin is not given, is synthetic.
    conn.execute(
        "INSERT INTO simulations (id, project_id, sli_id, config_json, status, started_at)
         VALUES ('s2', 'p', 'sli', '{}', 'done', 1)",
        [],
    )
    .unwrap();
    let origin: String = conn
        .query_row("SELECT origin FROM simulations WHERE id = 's2'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(origin, "synthetic");
}
