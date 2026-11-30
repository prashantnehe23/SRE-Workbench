//! Model settings in the operational store (R17): the provider keys a person typed into Settings,
//! the last check of each key, and a project's model configuration.
//!
//! Keys arrive here already in their stored form (encrypted by `llm::secrets::Vault`); this module
//! never sees a plain key and never decrypts one.

use llm::config::ProviderId;
use rusqlite::{Connection, OptionalExtension, params};

fn name(p: ProviderId) -> &'static str {
    match p {
        ProviderId::OpenAi => "openai",
        ProviderId::Mistral => "mistral",
    }
}

fn parse(s: &str) -> Option<ProviderId> {
    ProviderId::ALL.into_iter().find(|p| name(*p) == s)
}

/// Save `stored` (the encrypted form) as the key for `provider`, replacing any earlier one.
pub fn put_key(
    conn: &Connection,
    provider: ProviderId,
    stored: &str,
    now: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO provider_keys (provider, value, updated_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(provider) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![name(provider), stored, now],
    )?;
    Ok(())
}

/// Every stored key in its stored form, OpenAI first.
pub fn stored_keys(conn: &Connection) -> rusqlite::Result<Vec<(ProviderId, String)>> {
    let mut stmt = conn.prepare("SELECT provider, value FROM provider_keys")?;
    let mut rows: Vec<(ProviderId, String)> = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .filter_map(Result::ok)
        .filter_map(|(p, v)| parse(&p).map(|p| (p, v)))
        .collect();
    rows.sort_by_key(|(p, _)| *p);
    Ok(rows)
}

/// Remove the stored key of `provider`. True if there was one.
pub fn delete_key(conn: &Connection, provider: ProviderId) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "DELETE FROM provider_keys WHERE provider = ?1",
        [name(provider)],
    )? > 0)
}

/// The last check of the key in use for a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCheck {
    pub key_id: String,
    /// `valid`, `invalid` or `unverified`.
    pub status: String,
    pub checked_at: i64,
}

/// Record the result of checking the key whose identifier is `key_id`.
pub fn put_check(
    conn: &Connection,
    provider: ProviderId,
    key_id: &str,
    status: &str,
    now: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO key_checks (provider, key_id, status, checked_at) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT(provider) DO UPDATE SET key_id = excluded.key_id, status = excluded.status, checked_at = excluded.checked_at",
        params![name(provider), key_id, status, now],
    )?;
    Ok(())
}

pub fn get_check(conn: &Connection, provider: ProviderId) -> rusqlite::Result<Option<KeyCheck>> {
    conn.query_row(
        "SELECT key_id, status, checked_at FROM key_checks WHERE provider = ?1",
        [name(provider)],
        |r| {
            Ok(KeyCheck {
                key_id: r.get(0)?,
                status: r.get(1)?,
                checked_at: r.get(2)?,
            })
        },
    )
    .optional()
}

/// The project's model configuration as JSON, or `None` if it has never chosen one.
pub fn get_model_config(conn: &Connection, project_id: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT config_json FROM model_config WHERE project_id = ?1",
        [project_id],
        |r| r.get(0),
    )
    .optional()
}

pub fn set_model_config(
    conn: &Connection,
    project_id: &str,
    json: &str,
    now: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO model_config (project_id, config_json, updated_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(project_id) DO UPDATE SET config_json = excluded.config_json, updated_at = excluded.updated_at",
        params![project_id, json, now],
    )?;
    Ok(())
}

/// Every project's saved model configuration as `(project id, JSON)`.
pub fn all_model_configs(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut stmt =
        conn.prepare("SELECT project_id, config_json FROM model_config ORDER BY project_id")?;
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}
