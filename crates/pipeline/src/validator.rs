//! The fact validator (S2.9). The only code that sets a fact `verified` (R2).
//!
//! A proposed fact names its evidence (`envelope.evidence_ref` is the id of an `Evidence` node).
//! The validator checks that evidence is real:
//!
//! * **Code:** the cited file exists at the fact's commit, the cited line range lies inside it, and
//!   the cited symbol or value occurs in those lines. A citation with no symbol or value is not
//!   checkable and stays unverified.
//! * **Trace:** the cited trace id and span id exist in the span store.
//! * **Manifest and document** evidence cannot be checked yet and stay unverified.
//!
//! A pass sets the fact (and its evidence node) `verified`. A failure leaves it `proposed` and
//! returns the reason; [`StageEngine::validate_stage`] also writes the reason to `audit_log`.
//! Nothing is ever set to `approved` or `rejected` here: that is a person's decision (R4).

use std::fmt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use graph::{EdgeRecord, FactKey, GraphError, GraphStore, NodeKind, NodeRecord};
use rusqlite::params;
use sre_core::{Evidence, EvidenceLocator, FactEnvelope, Id, Stage, Status};

use crate::stage::{StageEngine, StageError, db, stage_str};

/// Largest file the validator will read when checking a citation.
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Shortest symbol or value that counts as a citation: a single character such as `(` occurs
/// almost anywhere and proves nothing.
const MIN_SYMBOL_CHARS: usize = 3;

#[derive(Debug)]
pub enum ValidatorError {
    Graph(GraphError),
    /// The fact being validated does not exist.
    NotFound(String),
    /// A source of evidence failed (not "the evidence is wrong": the check could not be made).
    Source(String),
}

impl fmt::Display for ValidatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Graph(e) => write!(f, "validator: {e}"),
            Self::NotFound(k) => write!(f, "validator: {k} does not exist"),
            Self::Source(m) => write!(f, "validator: {m}"),
        }
    }
}

impl std::error::Error for ValidatorError {}

impl From<GraphError> for ValidatorError {
    fn from(e: GraphError) -> Self {
        Self::Graph(e)
    }
}

/// Reads a file as it was at a commit.
pub trait CodeSource: Send + Sync {
    /// The file's text at `commit`, or `None` if the commit or the file does not exist.
    fn file_at(&self, commit: &str, path: &str) -> Result<Option<String>, ValidatorError>;
}

/// Tells whether a span exists in the span store.
pub trait SpanLookup: Send + Sync {
    fn has_span(&self, trace_id: &str, span_id: &str) -> Result<bool, ValidatorError>;
}

/// A git repository on disk, read with `git cat-file` (no checkout needed, so the answer is the
/// file at that commit and not whatever is in the working tree).
pub struct GitSource {
    repo: PathBuf,
}

impl GitSource {
    pub fn new(repo: impl Into<PathBuf>) -> Self {
        Self { repo: repo.into() }
    }
}

fn is_commit(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_safe_path(p: &str) -> bool {
    !p.is_empty()
        && !p.starts_with('/')
        && !p.starts_with('-')
        && !p.contains('\0')
        && !p.contains(':')
        && p.split('/').all(|part| part != ".." && part != ".")
}

impl GitSource {
    /// A git command on this repository, immune to `GIT_DIR` and friends in our environment.
    fn git(&self) -> Command {
        let mut c = Command::new("git");
        c.arg("-C")
            .arg(&self.repo)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        c
    }

    fn run(&self, mut cmd: Command) -> Result<Option<Vec<u8>>, ValidatorError> {
        let out = cmd
            .output()
            .map_err(|e| ValidatorError::Source(format!("cannot run git: {e}")))?;
        Ok(out.status.success().then_some(out.stdout))
    }
}

impl CodeSource for GitSource {
    fn file_at(&self, commit: &str, path: &str) -> Result<Option<String>, ValidatorError> {
        // Both values come from model output: only a hex commit and a plain relative path reach git.
        if !is_commit(commit) || !is_safe_path(path) {
            return Ok(None);
        }
        // Only a regular file counts. `ls-tree` gives the mode: a symlink (120000) would otherwise
        // read as its target's path text, and a submodule or directory is not a file.
        let mut tree = self.git();
        tree.args(["ls-tree", "-z", commit, "--", path]);
        let Some(entry) = self.run(tree)? else {
            return Ok(None);
        };
        let entry = String::from_utf8_lossy(&entry);
        let mode = entry.split(' ').next().unwrap_or("");
        if !matches!(mode, "100644" | "100755") {
            return Ok(None);
        }
        // Check the size before reading the content, so a huge blob is never buffered.
        let spec = format!("{commit}:{path}");
        let mut size = self.git();
        size.args(["cat-file", "-s", &spec]);
        let Some(size) = self.run(size)? else {
            return Ok(None);
        };
        let size: usize = String::from_utf8_lossy(&size)
            .trim()
            .parse()
            .unwrap_or(usize::MAX);
        if size > MAX_FILE_BYTES {
            return Ok(None);
        }
        let mut blob = self.git();
        blob.args(["cat-file", "blob", &spec]);
        Ok(self
            .run(blob)?
            .and_then(|bytes| String::from_utf8(bytes).ok()))
    }
}

impl SpanLookup for StageEngine {
    fn has_span(&self, trace_id: &str, span_id: &str) -> Result<bool, ValidatorError> {
        let conn = self
            .conn()
            .map_err(|e| ValidatorError::Source(e.to_string()))?;
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM spans WHERE trace_id = ?1 AND span_id = ?2)",
            params![trace_id, span_id],
            |r| r.get(0),
        )
        .map_err(|e| ValidatorError::Source(format!("span lookup: {e}")))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// The evidence checked out; the fact is now `verified`.
    Verified,
    /// The evidence did not check out (or could not be checked); the fact stays `proposed`.
    Unverified { reason: String },
    /// The fact was not `proposed`, so it was left alone.
    Skipped { status: Status },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Validation {
    pub fact: FactKey,
    pub verdict: Verdict,
}

pub struct Validator<'a> {
    graph: &'a dyn GraphStore,
    code: &'a dyn CodeSource,
    spans: &'a dyn SpanLookup,
}

enum Loaded {
    Node(NodeRecord),
    Edge(EdgeRecord),
}

impl<'a> Validator<'a> {
    pub fn new(
        graph: &'a dyn GraphStore,
        code: &'a dyn CodeSource,
        spans: &'a dyn SpanLookup,
    ) -> Self {
        Self { graph, code, spans }
    }

    /// Check one fact's evidence and, if it holds, set the fact `verified`.
    pub fn validate(&self, key: &FactKey) -> Result<Validation, ValidatorError> {
        let loaded = match key {
            FactKey::Node(id) => self
                .graph
                .get_node(id)?
                .map(Loaded::Node)
                .ok_or_else(|| ValidatorError::NotFound(key.to_string()))?,
            FactKey::Edge(k) => self
                .graph
                .get_edge(k)?
                .map(Loaded::Edge)
                .ok_or_else(|| ValidatorError::NotFound(key.to_string()))?,
        };
        let (status, body, own_evidence) = match &loaded {
            Loaded::Node(n) => (n.status, &n.body, n.kind == NodeKind::Evidence),
            Loaded::Edge(e) => (e.status, &e.body, false),
        };
        let done = |verdict| Validation {
            fact: key.clone(),
            verdict,
        };
        if status != Status::Proposed {
            return Ok(done(Verdict::Skipped { status }));
        }
        let unverified = |reason: String| Ok(done(Verdict::Unverified { reason }));

        let Some(envelope) = body
            .get("envelope")
            .and_then(|e| serde_json::from_value::<FactEnvelope>(e.clone()).ok())
        else {
            return unverified("the fact has no readable envelope".into());
        };

        // Find the evidence: the fact itself if it is an Evidence node, else the node it names.
        let (locator, evidence_id) = if own_evidence {
            match serde_json::from_value::<Evidence>(body.clone()) {
                Ok(e) => (e.locator, None),
                Err(e) => return unverified(format!("the evidence node is malformed: {e}")),
            }
        } else {
            let named = envelope.evidence_ref.as_str();
            let Ok(id) = Id::new(named) else {
                return unverified(format!("evidence_ref `{named}` is not an evidence node id"));
            };
            let Some(node) = self.graph.get_node(&id)? else {
                return unverified(format!("evidence node `{named}` does not exist"));
            };
            if node.kind != NodeKind::Evidence {
                return unverified(format!("`{named}` is not an evidence node"));
            }
            if node.status == Status::Rejected {
                return unverified(format!("evidence node `{named}` was rejected"));
            }
            match serde_json::from_value::<Evidence>(node.body) {
                Ok(e) => (e.locator, Some(id)),
                Err(e) => return unverified(format!("the evidence node is malformed: {e}")),
            }
        };

        if let Err(reason) = self.check(&locator, envelope.commit.as_deref())? {
            return unverified(reason);
        }

        // The evidence holds. This is the only place a fact becomes `verified` (R2). The evidence
        // node goes first: if the second write fails, the fact stays `proposed`, never `verified`
        // with unverified evidence.
        if let Some(id) = evidence_id
            && self
                .graph
                .get_node(&id)?
                .is_some_and(|n| n.status == Status::Proposed)
        {
            self.graph
                .set_status(&FactKey::Node(id), Status::Verified)?;
        }
        self.graph.set_status(key, Status::Verified)?;
        Ok(done(Verdict::Verified))
    }

    /// Validate many facts, in order.
    pub fn validate_all(&self, keys: &[FactKey]) -> Result<Vec<Validation>, ValidatorError> {
        keys.iter().map(|k| self.validate(k)).collect()
    }

    /// `Ok(Ok(()))` if the evidence holds, `Ok(Err(reason))` if it does not, `Err` if the check
    /// itself could not be made.
    fn check(
        &self,
        locator: &EvidenceLocator,
        commit: Option<&str>,
    ) -> Result<Result<(), String>, ValidatorError> {
        match locator {
            EvidenceLocator::Code {
                file,
                line_start,
                line_end,
                symbol,
            } => {
                let Some(commit) = commit else {
                    return Ok(Err(
                        "code evidence needs the fact's commit, which is missing".into(),
                    ));
                };
                let Some(text) = self.code.file_at(commit, file)? else {
                    return Ok(Err(format!("{file} does not exist at commit {commit}")));
                };
                let lines: Vec<&str> = text.lines().collect();
                let (start, end) = (*line_start as usize, *line_end as usize);
                if start == 0 || end < start || end > lines.len() {
                    return Ok(Err(format!(
                        "lines {start}-{end} are outside {file} ({} lines) at commit {commit}",
                        lines.len()
                    )));
                }
                let Some(symbol) = symbol
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| s.chars().count() >= MIN_SYMBOL_CHARS)
                else {
                    return Ok(Err(
                        "the citation names no symbol or value of at least 3 characters, so there is nothing to check in the lines"
                            .into(),
                    ));
                };
                if lines[start - 1..end].iter().any(|l| l.contains(symbol)) {
                    Ok(Ok(()))
                } else {
                    Ok(Err(format!(
                        "`{symbol}` does not occur in {file} lines {start}-{end} at commit {commit}"
                    )))
                }
            }
            EvidenceLocator::Trace { trace_id, span_id } => {
                if self.spans.has_span(trace_id, span_id)? {
                    Ok(Ok(()))
                } else {
                    Ok(Err(format!(
                        "trace {trace_id} span {span_id} is not in the span store"
                    )))
                }
            }
            EvidenceLocator::Manifest { .. } | EvidenceLocator::Doc { .. } => Ok(Err(
                "manifest and document evidence cannot be verified yet".into(),
            )),
        }
    }
}

impl StageEngine {
    /// Validate every fact a stage wrote. Each failure is written to `audit_log` with its reason
    /// (`fact_unverified`), so "why is this still proposed" has an answer.
    pub fn validate_stage(
        &self,
        run_id: &str,
        stage: Stage,
        code: &dyn CodeSource,
        now: i64,
    ) -> Result<Vec<Validation>, StageError> {
        let keys = self.intent_keys(run_id, stage)?;
        let validator = Validator::new(self.graph().as_ref(), code, self);
        let results = validator.validate_all(&keys).map_err(|e| StageError::Db {
            context: "validate stage".into(),
            message: e.to_string(),
        })?;
        let conn = self.conn()?;
        for v in &results {
            if let Verdict::Unverified { reason } = &v.verdict {
                conn.execute(
                    "INSERT INTO audit_log (actor, action, object, before_json, after_json, at) VALUES ('validator', 'fact_unverified', ?1, NULL, ?2, ?3)",
                    params![
                        format!("run {run_id} stage {} {}", stage_str(stage), v.fact),
                        serde_json::json!({"reason": reason}).to_string(),
                        now
                    ],
                )
                .map_err(db("record validation failure"))?;
            }
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::{is_commit, is_safe_path};

    #[test]
    fn only_hex_commits_and_plain_relative_paths_are_accepted() {
        for ok in ["deadbeef", "dedc0178918e260823323b8d95005a8cb924b007"] {
            assert!(is_commit(ok), "{ok}");
        }
        for bad in [
            "",
            "abc",
            "--output=x",
            "HEAD",
            "main",
            "dead beef",
            "deadbeef;ls",
            "-deadbeef1",
            "deadbeeg",
        ] {
            assert!(!is_commit(bad), "{bad}");
        }
        for ok in ["src/a.go", "a.txt", "src/deep/er/file.rs"] {
            assert!(is_safe_path(ok), "{ok}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../b",
            "./a",
            "a/./b",
            "-x",
            "a:b",
            "a\0b",
        ] {
            assert!(!is_safe_path(bad), "{bad:?}");
        }
    }
}
