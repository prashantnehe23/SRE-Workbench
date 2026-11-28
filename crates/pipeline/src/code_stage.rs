//! The code stage's deterministic half (S4.2, R3): structural extraction turned into facts.
//!
//! For each service directory the repository scan found ([`ingest::repo::RepoScan`]) the Go and
//! JavaScript files are read, analysed ([`analysis::extract`]) and the findings become:
//!
//! * a `Component` for each inbound handler (kind `compute`) and each distinct outbound call (kind
//!   `synchronous_call`, or `queue` for a publish), under its service (`Service HAS Component`);
//! * a `CALLS` edge from an outbound call's component to the service it calls (when that service is
//!   in the graph), carrying `timeout_ms` and `retries` when every call site agrees on them. It
//!   starts at the component, not the service, so it never collides with the topology stage's
//!   service-to-service edge;
//! * a `Rule` (`Component HAS Rule`) for each timeout, retry and each step of what happens to an
//!   error from a call: where it is made and in each caller that receives it. Every call site of a
//!   component keeps its own rules; the component is one per service, target and method.
//!
//! Every fact has `source = code`, stage `code`, status `proposed`, the repository's commit (R1) and
//! an `Evidence` node whose code locator cites the file, the lines and a symbol that is really on
//! those lines, so the validator (S2.9) can verify it. Text taken from the source (symbols, rule
//! statements, names) is redacted, and a citation on a line the secret scan flagged carries no source
//! text at all (R12).
//!
//! The stage refuses a checkout with uncommitted changes: the facts would cite a commit that does
//! not contain the code they were read from. Minified and bundled files, and files that cannot be
//! read as text, are skipped and reported.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use analysis::{CallKind, Extraction, Loc, OutboundCall};
use graph::{Batch, EdgeKind, EdgeRecord, NodeKind, NodeRecord};
use ingest::repo::{RepoScan, SecretLocation};
use sre_core::redact::Redactor;
use sre_core::{
    CallMode, Calls, Component, ComponentKind, Confidence, Evidence, EvidenceLocator, EvidenceRef,
    FactEnvelope, Has, Id, Rule, RuleKind, Source, Stage, Timestamp,
};

use crate::stage::{StageEngine, StageError};

/// Largest source file read.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// A line longer than this marks a file as minified or generated.
const MAX_LINE_CHARS: usize = 4000;

#[derive(Debug)]
pub enum CodeStageError {
    /// Tracked files differ from the commit the facts would cite.
    DirtyCheckout {
        commit: String,
    },
    Io {
        path: String,
        message: String,
    },
    Stage(StageError),
}

impl fmt::Display for CodeStageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DirtyCheckout { commit } => write!(
                f,
                "the checkout has uncommitted changes, so facts read from it would not hold at commit {commit}; commit or stash them first"
            ),
            Self::Io { path, message } => write!(f, "{path}: {message}"),
            Self::Stage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CodeStageError {}

impl From<StageError> for CodeStageError {
    fn from(e: StageError) -> Self {
        Self::Stage(e)
    }
}

/// What the stage did, besides the facts.
#[derive(Debug, Clone, Default)]
pub struct CodeReport {
    /// Mapped services that are not in the graph, so nothing was attached to them.
    pub services_not_in_graph: Vec<String>,
    /// Outbound calls whose target service is not in the graph (the component exists, the edge does not).
    pub unresolved_targets: Vec<String>,
    /// Files analysed.
    pub files: usize,
    /// Source files that were not analysed, with the reason.
    pub skipped_files: Vec<(String, &'static str)>,
}

/// What reading the repository gave.
#[derive(Debug, Clone, Default)]
pub struct Extracted {
    /// `(service, findings)` per analysed file.
    pub findings: Vec<(String, Extraction)>,
    /// Source files left out, with the reason (`minified or generated`, `not UTF-8 text`, ...).
    pub skipped: Vec<(String, &'static str)>,
}

fn is_source(rel: &str) -> bool {
    let lower = rel.to_lowercase();
    let ext_ok = [".go", ".js", ".mjs", ".cjs"]
        .iter()
        .any(|e| lower.ends_with(e));
    let skip_name = lower.ends_with("_test.go")
        || lower.ends_with(".pb.go")
        || lower.ends_with(".test.js")
        || lower.ends_with(".spec.js")
        || lower.ends_with(".min.js")
        || lower.ends_with(".bundle.js");
    let skip_dir = lower.split('/').any(|p| {
        matches!(
            p,
            "node_modules"
                | "genproto"
                | "vendor"
                | "test"
                | "tests"
                | "__tests__"
                | ".git"
                | "dist"
                | "build"
                | ".next"
                | "out"
        )
    });
    ext_ok && !skip_name && !skip_dir
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = read.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for e in entries {
        let path = e.path();
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            collect(root, &path, out);
        } else if kind.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel = rel.to_string_lossy().replace('\\', "/");
            if is_source(&rel) {
                out.push(rel);
            }
        }
    }
}

/// Read and analyse the source of every mapped service. A file that cannot be read as text, is too
/// large or looks minified is skipped and reported; it never stops the run.
pub fn extract_repo(repo: &Path, scan: &RepoScan) -> Result<Extracted, CodeStageError> {
    let mut all = Extracted::default();
    for svc in &scan.services {
        let mut files = Vec::new();
        collect(repo, &repo.join(&svc.dir), &mut files);
        for rel in files {
            let path = repo.join(&rel);
            if std::fs::metadata(&path).map_or(true, |m| m.len() > MAX_FILE_BYTES) {
                all.skipped.push((rel, "too large"));
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                all.skipped.push((rel, "unreadable"));
                continue;
            };
            let Ok(text) = String::from_utf8(bytes) else {
                all.skipped.push((rel, "not UTF-8 text"));
                continue;
            };
            if text.lines().any(|l| l.chars().count() > MAX_LINE_CHARS) {
                all.skipped.push((rel, "minified or generated"));
                continue;
            }
            match analysis::extract(&rel, &text) {
                Ok(found) => all.findings.push((svc.service.clone(), found)),
                Err(_) => all.skipped.push((rel, "could not be parsed")),
            }
        }
    }
    Ok(all)
}

/// A short stable hash (FNV-1a), for ids that must tell apart text that sanitising would merge.
pub(crate) fn short_hash(s: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

/// `raw` as an id part: unusual characters become `_`, and if that changed anything a hash of the
/// original is added so `GET /a/b` and `GET /a_b` stay distinct.
pub(crate) fn safe(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned == raw {
        cleaned
    } else {
        format!("{cleaned}~{}", short_hash(raw))
    }
}

/// Where a fact is cited in the source, and how sure the extractor is of it.
struct Cite<'a> {
    loc: &'a Loc,
    symbol: &'a str,
    confidence: f64,
}

struct Maker<'a> {
    commit: &'a str,
    now: Timestamp,
    redactor: Redactor,
    /// Lines the secret scan flagged, by file.
    secret_lines: BTreeMap<&'a str, Vec<(usize, usize)>>,
    nodes: BTreeMap<Id, NodeRecord>,
    edges: Vec<EdgeRecord>,
}

impl Maker<'_> {
    fn envelope(&self, confidence: f64, evidence: &Id) -> Option<FactEnvelope> {
        Some(
            FactEnvelope::new(
                Source::Code,
                Confidence::new(confidence).ok()?,
                EvidenceRef::new(evidence.as_str()).ok()?,
                Stage::Code,
                self.now,
            )
            .with_commit(self.commit),
        )
    }

    fn redact(&self, text: &str) -> String {
        self.redactor.redact(text)
    }

    /// An evidence node citing `cite`; its id is derived from the fact's id.
    fn evidence(&mut self, fact_id: &str, cite: &Cite<'_>) -> Option<Id> {
        let id = Id::new(format!("evidence:{fact_id}")).ok()?;
        let flagged = self
            .secret_lines
            .get(cite.loc.file.as_str())
            .is_some_and(|ranges| {
                ranges.iter().any(|(a, b)| {
                    (*a as u32) <= cite.loc.line_end && cite.loc.line_start <= *b as u32
                })
            });
        // A citation on a line that holds a secret carries no source text; one that merely looks
        // like a secret is redacted. Either will fail verification, which is the safe outcome.
        let symbol = if flagged {
            "[REDACTED:secret]".to_owned()
        } else {
            self.redact(cite.symbol)
        };
        let env = self.envelope(cite.confidence, &id)?;
        let ev = Evidence {
            id: id.clone(),
            locator: EvidenceLocator::Code {
                file: cite.loc.file.clone(),
                line_start: cite.loc.line_start,
                line_end: cite.loc.line_end,
                symbol: Some(symbol),
            },
            envelope: env,
        };
        self.nodes.insert(
            id.clone(),
            NodeRecord::new(NodeKind::Evidence, &id, &ev).ok()?,
        );
        Some(id)
    }

    fn has(&mut self, from: &Id, to: &Id, confidence: f64, evidence: &Id) {
        let Some(env) = self.envelope(confidence, evidence) else {
            return;
        };
        let edge = Has {
            from: from.clone(),
            to: to.clone(),
            envelope: env,
        };
        if let Ok(e) = EdgeRecord::new(EdgeKind::Has, from, to, &edge) {
            self.edges.push(e);
        }
    }

    fn component(
        &mut self,
        service: &str,
        id: &str,
        name: &str,
        kind: ComponentKind,
        cite: &Cite<'_>,
    ) -> Option<Id> {
        let cid = Id::new(id).ok()?;
        if self.nodes.contains_key(&cid) {
            return Some(cid);
        }
        let ev = self.evidence(id, cite)?;
        let service_id = Id::new(format!("service:{service}")).ok()?;
        let c = Component {
            id: cid.clone(),
            service_id: service_id.clone(),
            name: self.redact(name),
            kind,
            envelope: self.envelope(cite.confidence, &ev)?,
        };
        self.nodes.insert(
            cid.clone(),
            NodeRecord::new(NodeKind::Component, &cid, &c).ok()?,
        );
        self.has(&service_id, &cid, cite.confidence, &ev);
        Some(cid)
    }

    fn rule(&mut self, component: &Id, id: &str, kind: RuleKind, statement: &str, cite: &Cite<'_>) {
        let Ok(rid) = Id::new(id) else { return };
        if self.nodes.contains_key(&rid) {
            return;
        }
        let Some(ev) = self.evidence(id, cite) else {
            return;
        };
        let Some(env) = self.envelope(cite.confidence, &ev) else {
            return;
        };
        let rule = Rule {
            id: rid.clone(),
            component_id: component.clone(),
            kind,
            statement: self.redact(statement),
            envelope: env,
        };
        if let Ok(n) = NodeRecord::new(NodeKind::Rule, &rid, &rule) {
            self.nodes.insert(rid.clone(), n);
            self.has(component, &rid, cite.confidence, &ev);
        }
    }
}

fn millis_text(ms: u64) -> String {
    if ms.is_multiple_of(1000) {
        format!("{} s", ms / 1000)
    } else {
        format!("{ms} ms")
    }
}

/// The value every call site agrees on, or `None` if they differ or any is unknown.
fn agreed<T: PartialEq + Copy>(values: impl Iterator<Item = Option<T>>) -> Option<T> {
    let mut all = values;
    let first = all.next()??;
    all.all(|v| v == Some(first)).then_some(first)
}

/// One outbound call component: its service, label and every place it is called from.
struct Group<'a> {
    service: &'a str,
    label: String,
    target: Option<String>,
    calls: Vec<&'a OutboundCall>,
}

/// Turn findings into the stage's output. `exists` says whether a service is in the graph.
pub fn build(
    scan: &RepoScan,
    findings: &[(String, Extraction)],
    exists: &dyn Fn(&str) -> bool,
    now: Timestamp,
) -> (Batch, CodeReport) {
    let mut secret_lines: BTreeMap<&str, Vec<(usize, usize)>> = BTreeMap::new();
    for SecretLocation {
        file,
        line,
        end_line,
        ..
    } in &scan.secrets
    {
        secret_lines
            .entry(file.as_str())
            .or_default()
            .push((*line, *end_line));
    }
    let mut m = Maker {
        commit: &scan.commit,
        now,
        redactor: Redactor::standard(),
        secret_lines,
        nodes: BTreeMap::new(),
        edges: Vec::new(),
    };
    let mut report = CodeReport {
        files: findings.len(),
        ..CodeReport::default()
    };
    let mut not_in_graph: Vec<String> = Vec::new();
    let mut unresolved: Vec<String> = Vec::new();
    // One component per (service, target, method), however many places call it.
    let mut groups: BTreeMap<String, Group<'_>> = BTreeMap::new();

    for (service, ex) in findings {
        if !exists(service) {
            not_in_graph.push(service.clone());
            continue;
        }
        for h in &ex.handlers {
            m.component(
                service,
                &format!("component:{service}.handler.{}", safe(&m.redact(&h.name))),
                &format!("{service}: handles {}", h.name),
                ComponentKind::Compute,
                &Cite {
                    loc: &h.loc,
                    symbol: &h.symbol,
                    confidence: 0.9,
                },
            );
        }
        for c in &ex.calls {
            let target = c.target_hint.clone().filter(|t| exists(t));
            let label = target
                .clone()
                .or_else(|| c.target_hint.clone())
                .unwrap_or_else(|| "unknown".into());
            let id = format!(
                "component:{service}.call.{}.{}",
                safe(&m.redact(&label)),
                safe(&m.redact(&c.method))
            );
            groups
                .entry(id)
                .or_insert_with(|| Group {
                    service,
                    label,
                    target,
                    calls: Vec::new(),
                })
                .calls
                .push(c);
        }
    }

    for (cid_text, g) in &groups {
        let first = g.calls[0];
        let kind = if first.kind == CallKind::Queue {
            ComponentKind::Queue
        } else {
            ComponentKind::SynchronousCall
        };
        let confidence = if g.target.is_some() { 0.9 } else { 0.7 };
        let Some(cid) = m.component(
            g.service,
            cid_text,
            &format!("{} → {}: {}", g.service, g.label, first.method),
            kind,
            &Cite {
                loc: &first.loc,
                symbol: &first.symbol,
                confidence,
            },
        ) else {
            continue;
        };
        match &g.target {
            Some(t) => {
                let to = Id::new(format!("service:{t}")).ok();
                let ev = Id::new(format!("evidence:{cid_text}")).ok();
                if let (Some(to), Some(ev)) = (to, ev)
                    && let Some(env) = m.envelope(confidence, &ev)
                {
                    // The edge states a timeout or retry count only when every call site agrees; the
                    // per-site rules below always say what each one does.
                    let calls = Calls {
                        from: cid.clone(),
                        to: to.clone(),
                        protocol: match first.kind {
                            CallKind::Grpc => "grpc",
                            CallKind::Http => "http",
                            CallKind::Queue => "kafka",
                        }
                        .to_owned(),
                        mode: if first.kind == CallKind::Queue {
                            CallMode::Async
                        } else {
                            CallMode::Sync
                        },
                        call_count: None,
                        timeout_ms: agreed(
                            g.calls
                                .iter()
                                .map(|c| c.timeout.as_ref().and_then(|t| t.millis)),
                        ),
                        retries: agreed(
                            g.calls
                                .iter()
                                .map(|c| c.retries.as_ref().and_then(|r| r.attempts)),
                        ),
                        envelope: env,
                    };
                    if let Ok(e) = EdgeRecord::new(EdgeKind::Calls, &cid, &to, &calls) {
                        m.edges.push(e);
                    }
                }
            }
            None => unresolved.push(format!("{}: {}", g.service, first.method)),
        }
        let base = cid_text.trim_start_matches("component:").to_owned();
        for c in &g.calls {
            // Each call site keeps its own rules: the same method called in two branches may be
            // handled differently in each.
            let site = format!("{}L{}", short_hash(&c.loc.file), c.loc.line_start);
            if let Some(t) = &c.timeout {
                let value = t.millis.map_or_else(
                    || format!("a timeout set by `{}`", t.expr),
                    |ms| format!("a timeout of {} (`{}`)", millis_text(ms), t.expr),
                );
                m.rule(
                    &cid,
                    &format!("rule:{base}@{site}.timeout"),
                    RuleKind::Timeout,
                    &format!(
                        "The {} call in `{}` runs under {value}.",
                        c.method, c.function
                    ),
                    &Cite {
                        loc: &t.loc,
                        symbol: &t.symbol,
                        confidence: if t.millis.is_some() { 0.9 } else { 0.7 },
                    },
                );
            }
            if let Some(r) = &c.retries {
                let n = r
                    .attempts
                    .map_or(String::new(), |n| format!(" ({n} attempts)"));
                m.rule(
                    &cid,
                    &format!("rule:{base}@{site}.retry"),
                    RuleKind::Retry,
                    &format!(
                        "The {} call in `{}` is retried via `{}`{n}.",
                        c.method, c.function, r.setting
                    ),
                    &Cite {
                        loc: &r.loc,
                        symbol: &r.symbol,
                        confidence: 0.8,
                    },
                );
            }
            for (i, h) in c.handling.iter().enumerate() {
                let statement = if h.depth == 0 {
                    format!(
                        "In `{}`, an error from the {} call is {}.",
                        h.function, c.method, h.action
                    )
                } else {
                    format!(
                        "`{}` receives that error (from the {} call, passed up) and it is {}.",
                        h.function, c.method, h.action
                    )
                };
                m.rule(
                    &cid,
                    &format!("rule:{base}@{site}.error.{i}.{}", safe(&h.function)),
                    RuleKind::ErrorHandling,
                    &statement,
                    &Cite {
                        loc: &h.loc,
                        symbol: &h.symbol,
                        confidence: if h.depth == 0 { 0.9 } else { 0.8 },
                    },
                );
            }
        }
    }
    not_in_graph.sort();
    not_in_graph.dedup();
    unresolved.sort();
    unresolved.dedup();
    report.services_not_in_graph = not_in_graph;
    report.unresolved_targets = unresolved;
    (
        Batch {
            nodes: m.nodes.into_values().collect(),
            edges: m.edges,
        },
        report,
    )
}

/// Run the code stage: read the checkout, extract, write the facts in one batch. Refuses a dirty
/// checkout (checked again here, not only at scan time). Services must already be in the project's
/// graph (the topology stage put them there).
pub fn run_code_stage(
    engine: &StageEngine,
    run_id: &str,
    repo: &Path,
    scan: &RepoScan,
    now: i64,
) -> Result<CodeReport, CodeStageError> {
    let dirty_now = ingest::repo::is_dirty(repo).map_err(|e| CodeStageError::Io {
        path: repo.display().to_string(),
        message: e.to_string(),
    })?;
    if scan.dirty || dirty_now {
        return Err(CodeStageError::DirtyCheckout {
            commit: scan.commit.clone(),
        });
    }
    let extracted = extract_repo(repo, scan)?;
    engine.start(run_id, Stage::Code, now)?;
    let graph = engine.graph().clone();
    let exists = |name: &str| {
        Id::new(format!("service:{name}"))
            .ok()
            .is_some_and(|id| graph.get_node(&id).ok().flatten().is_some())
    };
    let (batch, mut report) = build(scan, &extracted.findings, &exists, Timestamp(now));
    report.skipped_files = extracted.skipped;
    engine.complete(run_id, Stage::Code, &batch, now)?;
    Ok(report)
}
