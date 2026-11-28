//! Telemetry import (S3.2): OTLP JSON trace files into the `spans` table.
//!
//! * **One transaction per file.** The whole file is read and checked first, then written in one
//!   transaction, so a rejected or failed file leaves nothing behind (DESIGN 12.3).
//! * **De-duplicated** on trace id + span id: a span already stored is left as it is, so importing
//!   a file twice changes nothing. (Spans arriving out of order or repeated are normal, DESIGN 12.3.)
//! * **Malformed files are rejected** with a message that names the file and the first bad record,
//!   as `resourceSpans[0].scopeSpans[1].spans[17]`, in file order, whether the fault is a wrong
//!   type or a bad value. Only text that is not JSON at all is reported by line and column.
//!
//! This is also the storage path the live receiver (S3.3) uses, through [`import_bytes`].
//!
//! Attributes are stored as they arrive and can hold credentials (URLs, headers, SQL). Nothing
//! here logs or returns them; whatever later reads `attributes_json` into a prompt, an API
//! response or a log must redact or allowlist first (R12).

use std::fmt;
use std::path::Path;

use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};

/// What an import did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    /// Spans in the file.
    pub spans_in_file: u64,
    /// Spans newly stored.
    pub inserted: u64,
    /// Spans skipped because that trace id + span id was already stored (or repeated in the file).
    pub duplicates: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ImportError {
    Io {
        file: String,
        message: String,
    },
    /// The text is not JSON.
    Json {
        file: String,
        line: usize,
        column: usize,
        message: String,
    },
    /// A record is invalid. `path` locates it, for example `resourceSpans[0].scopeSpans[0].spans[3]`.
    Record {
        file: String,
        path: String,
        message: String,
    },
    /// SQLite failed; the transaction was rolled back.
    Db {
        file: String,
        message: String,
    },
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { file, message } => write!(f, "{file}: cannot read: {message}"),
            Self::Json {
                file,
                line,
                column,
                message,
            } => {
                write!(
                    f,
                    "{file}: not valid JSON at line {line} column {column}: {message}"
                )
            }
            Self::Record {
                file,
                path,
                message,
            } => write!(f, "{file}: {path}: {message}"),
            Self::Db { file, message } => {
                write!(f, "{file}: nothing was imported (rolled back): {message}")
            }
        }
    }
}

impl std::error::Error for ImportError {}

/// A checked span, ready to store.
struct Row {
    trace_id: String,
    span_id: String,
    parent: Option<String>,
    service: String,
    name: String,
    kind: &'static str,
    start: i64,
    end: i64,
    status: &'static str,
    attributes: String,
    links: String,
}

fn shorten(s: &str) -> String {
    s.chars().take(16).collect()
}

fn all_zero(s: &str) -> bool {
    s.bytes().all(|b| b == b'0')
}

/// A trace or span id: `len` hex characters, not all zero (the OTLP rules).
fn hex_id(value: Option<&str>, len: usize, field: &str) -> Result<String, String> {
    match value {
        Some(v) if v.len() == len && v.bytes().all(|b| b.is_ascii_hexdigit()) => {
            if all_zero(v) {
                Err(format!(
                    "`{field}` is all zeros, which OTLP defines as invalid"
                ))
            } else {
                Ok(v.to_ascii_lowercase())
            }
        }
        Some(v) => Err(format!(
            "`{field}` must be {len} hex characters, got `{}`",
            shorten(v)
        )),
        None => Err(format!("`{field}` is missing")),
    }
}

/// An optional string field; present but not a string is an error that names the field.
fn opt_str<'a>(obj: &'a Value, field: &str) -> Result<Option<&'a str>, String> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("`{field}` must be a string")),
    }
}

/// An optional array field, empty when absent.
fn opt_array<'a>(obj: &'a Value, field: &str) -> Result<&'a [Value], String> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(a)) => Ok(a),
        Some(_) => Err(format!("`{field}` must be an array")),
    }
}

fn nanos(value: Option<&Value>, field: &str) -> Result<i64, String> {
    let n = match value {
        Some(Value::String(s)) => s.parse::<i64>().ok(),
        Some(Value::Number(n)) => n.as_i64(),
        _ => None,
    };
    n.filter(|n| *n >= 0)
        .ok_or_else(|| format!("`{field}` must be a non-negative integer of nanoseconds"))
}

fn kind(value: Option<&Value>) -> Result<&'static str, String> {
    const NAMES: [&str; 6] = [
        "unspecified",
        "internal",
        "server",
        "client",
        "producer",
        "consumer",
    ];
    let bad = || "`kind` must be 0 to 5 or a SPAN_KIND_ name".to_owned();
    match value {
        None | Some(Value::Null) => Ok(NAMES[0]),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|n| NAMES.get(n as usize))
            .copied()
            .ok_or_else(bad),
        Some(Value::String(s)) => {
            let want = s.trim_start_matches("SPAN_KIND_").to_ascii_lowercase();
            NAMES.iter().find(|n| **n == want).copied().ok_or_else(bad)
        }
        Some(_) => Err(bad()),
    }
}

fn status(value: Option<&Value>) -> Result<&'static str, String> {
    const NAMES: [&str; 3] = ["unset", "ok", "error"];
    let bad = || "`status.code` must be 0 to 2 or a STATUS_CODE_ name".to_owned();
    match value.and_then(|s| s.get("code")) {
        None | Some(Value::Null) => Ok(NAMES[0]),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|n| NAMES.get(n as usize))
            .copied()
            .ok_or_else(bad),
        Some(Value::String(s)) => {
            let want = s.trim_start_matches("STATUS_CODE_").to_ascii_lowercase();
            NAMES.iter().find(|n| **n == want).copied().ok_or_else(bad)
        }
        Some(_) => Err(bad()),
    }
}

/// An OTLP `AnyValue` as plain JSON.
fn any_value(v: &Value) -> Value {
    let Some(map) = v.as_object() else {
        return Value::Null;
    };
    if let Some(s) = map.get("stringValue") {
        return s.clone();
    }
    if let Some(i) = map.get("intValue") {
        return match i {
            Value::String(s) => s.parse::<i64>().map_or_else(|_| i.clone(), |n| json!(n)),
            other => other.clone(),
        };
    }
    for k in ["boolValue", "doubleValue", "bytesValue"] {
        if let Some(x) = map.get(k) {
            return x.clone();
        }
    }
    if let Some(items) = map
        .get("arrayValue")
        .and_then(|a| a.get("values"))
        .and_then(Value::as_array)
    {
        return Value::Array(items.iter().map(any_value).collect());
    }
    if let Some(items) = map
        .get("kvlistValue")
        .and_then(|a| a.get("values"))
        .and_then(Value::as_array)
    {
        let mut out = Map::new();
        for kv in items {
            if let (Some(k), Some(v)) = (kv.get("key").and_then(Value::as_str), kv.get("value")) {
                out.insert(k.to_owned(), any_value(v));
            }
        }
        return Value::Object(out);
    }
    Value::Null
}

fn attributes(list: &[Value]) -> Result<Value, String> {
    let mut out = Map::new();
    for (i, kv) in list.iter().enumerate() {
        let key = opt_str(kv, "key")
            .map_err(|m| format!("attributes[{i}]: {m}"))?
            .ok_or_else(|| format!("attributes[{i}]: `key` is missing"))?;
        if let Some(v) = kv.get("value") {
            out.insert(key.to_owned(), any_value(v));
        }
    }
    Ok(Value::Object(out))
}

fn service_name(resource: Option<&Value>) -> Result<String, String> {
    let list = match resource {
        Some(r) => opt_array(r, "attributes")?,
        None => &[],
    };
    for (i, kv) in list.iter().enumerate() {
        if opt_str(kv, "key").map_err(|m| format!("attributes[{i}]: {m}"))? == Some("service.name")
        {
            return kv
                .get("value")
                .and_then(|v| v.get("stringValue"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| "`service.name` must be a non-empty string".to_owned());
        }
    }
    Err("no `service.name` resource attribute".to_owned())
}

fn row(span: &Value, service: &str) -> Result<Row, String> {
    if !span.is_object() {
        return Err("a span must be an object".into());
    }
    let trace_id = hex_id(opt_str(span, "traceId")?, 32, "traceId")?;
    let span_id = hex_id(opt_str(span, "spanId")?, 16, "spanId")?;
    // An empty or all-zero parent id means "no parent" in OTLP.
    let parent = match opt_str(span, "parentSpanId")? {
        None | Some("") => None,
        Some(p) if p.len() == 16 && all_zero(p) => None,
        p => Some(hex_id(p, 16, "parentSpanId")?),
    };
    let name = opt_str(span, "name")?
        .filter(|n| !n.is_empty())
        .ok_or("`name` is missing or empty")?
        .to_owned();
    let start = nanos(span.get("startTimeUnixNano"), "startTimeUnixNano")?;
    let end = nanos(span.get("endTimeUnixNano"), "endTimeUnixNano")?;
    if end < start {
        return Err("the span ends before it starts".into());
    }
    let mut links = Vec::new();
    for (i, l) in opt_array(span, "links")?.iter().enumerate() {
        let at = |m: String| format!("links[{i}]: {m}");
        let t = hex_id(opt_str(l, "traceId").map_err(at)?, 32, "traceId").map_err(at)?;
        let s = hex_id(opt_str(l, "spanId").map_err(at)?, 16, "spanId").map_err(at)?;
        links.push(json!({"trace_id": t, "span_id": s}));
    }
    Ok(Row {
        trace_id,
        span_id,
        parent,
        service: service.to_owned(),
        name,
        kind: kind(span.get("kind"))?,
        start,
        end,
        status: status(span.get("status"))?,
        attributes: attributes(opt_array(span, "attributes")?)?.to_string(),
        links: Value::Array(links).to_string(),
    })
}

/// Import a file of OTLP JSON traces. `file` is used only to name it in errors.
pub fn import_bytes(
    conn: &mut Connection,
    bytes: &[u8],
    file: &str,
) -> Result<ImportReport, ImportError> {
    let doc: Value = serde_json::from_slice(bytes).map_err(|e| ImportError::Json {
        file: file.to_owned(),
        line: e.line(),
        column: e.column(),
        message: e.to_string(),
    })?;
    let record = |path: String, message: String| ImportError::Record {
        file: file.to_owned(),
        path,
        message,
    };
    let resources = match doc.get("resourceSpans") {
        Some(Value::Array(a)) => a,
        Some(_) => {
            return Err(record(
                "resourceSpans".into(),
                "`resourceSpans` must be an array".into(),
            ));
        }
        None => {
            return Err(record(
                "resourceSpans".into(),
                "`resourceSpans` is missing".into(),
            ));
        }
    };

    // Check every record, in file order, before touching the database: the first bad record is
    // the one reported, whether its fault is a wrong type or a bad value.
    let mut rows = Vec::new();
    for (r, rs) in resources.iter().enumerate() {
        if !rs.is_object() {
            return Err(record(
                format!("resourceSpans[{r}]"),
                "must be an object".into(),
            ));
        }
        let service = service_name(rs.get("resource"))
            .map_err(|m| record(format!("resourceSpans[{r}].resource"), m))?;
        let scopes =
            opt_array(rs, "scopeSpans").map_err(|m| record(format!("resourceSpans[{r}]"), m))?;
        for (s, ss) in scopes.iter().enumerate() {
            let scope_path = format!("resourceSpans[{r}].scopeSpans[{s}]");
            let spans = opt_array(ss, "spans").map_err(|m| record(scope_path.clone(), m))?;
            for (n, span) in spans.iter().enumerate() {
                rows.push(
                    row(span, &service)
                        .map_err(|m| record(format!("{scope_path}.spans[{n}]"), m))?,
                );
            }
        }
    }

    let db = |e: rusqlite::Error| ImportError::Db {
        file: file.to_owned(),
        message: e.to_string(),
    };
    let tx = conn.transaction().map_err(db)?;
    let mut inserted = 0u64;
    {
        // `ON CONFLICT ... DO NOTHING` ignores only a repeated span; unlike `OR IGNORE` it never
        // swallows a NOT NULL or CHECK failure.
        let mut insert = tx
            .prepare(
                "INSERT INTO spans (trace_id, span_id, parent_span_id, service, name, kind, start_unix_nano, end_unix_nano, status_code, attributes_json, links_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
                 ON CONFLICT (trace_id, span_id) DO NOTHING",
            )
            .map_err(db)?;
        for r in &rows {
            inserted += insert
                .execute(params![
                    r.trace_id,
                    r.span_id,
                    r.parent,
                    r.service,
                    r.name,
                    r.kind,
                    r.start,
                    r.end,
                    r.status,
                    r.attributes,
                    r.links
                ])
                .map_err(db)? as u64;
        }
    }
    tx.commit().map_err(db)?;
    let spans_in_file = rows.len() as u64;
    Ok(ImportReport {
        spans_in_file,
        inserted,
        duplicates: spans_in_file - inserted,
    })
}

/// Import an OTLP JSON trace file from disk.
pub fn import_file(conn: &mut Connection, path: &Path) -> Result<ImportReport, ImportError> {
    let name = path.display().to_string();
    let bytes = std::fs::read(path).map_err(|e| ImportError::Io {
        file: name.clone(),
        message: e.to_string(),
    })?;
    import_bytes(conn, &bytes, &name)
}
