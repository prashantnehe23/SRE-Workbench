//! Business-rule enrichment (S4.3): the model explains the rules around each call.
//!
//! For each component on the journey the model is given the journey's readable facts (the context
//! builder, R10), the component's extracted structure (its calls, timeouts, retries and what the
//! extractor found about errors) and the cited code, read at the commit. It proposes rules such as
//! "on timeout the request is aborted and an error is returned to the user", each citing a file,
//! lines and a symbol.
//!
//! What comes back is data, never trusted (R2, R11):
//! * every answer is checked against the code stage's JSON Schema, with one repair attempt (S2.5);
//! * each finding becomes a `Rule` fact with `source = llm`, status `proposed`, the commit, and an
//!   `Evidence` node built from the finding's own citation; nothing is `verified` here;
//! * the validator (S2.9) then checks each citation against the file at the commit. A rule whose
//!   citation does not hold stays `proposed` and is shown as unverified, never hidden;
//! * a finding about a component other than the one asked about cannot be attached to anything
//!   and is reported as rejected, not written.
//!
//! [`run_code_stage_with_enrichment`] is the whole code stage: extract, validate, enrich, validate,
//! complete, written in steps by a running stage (`StageEngine::append`), so a failure or a cost cap
//! half way leaves no partial output and the stage can be run again.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use graph::{Batch, EdgeKind, EdgeRecord, NodeKind, NodeRecord, StoredFact};
use ingest::repo::RepoScan;
use llm::provider::{ChatRequest, Provider, ProviderError};
use llm::structured::{StructuredError, ValidityTally, run_structured};
use serde_json::Value;
use sre_core::redact::Redactor;
use sre_core::{
    Component, Confidence, Evidence, EvidenceLocator, EvidenceRef, FactEnvelope, Has, Id, Rule,
    RuleKind, Source, Stage, Status, Timestamp,
};

use crate::code_stage::{CodeReport, CodeStageError, build, extract_repo, safe, short_hash};
use crate::context::{ContextError, ContextRequest, build as build_context, journey_facts};
use crate::gate::readable_facts;
use crate::skills::skill_for;
use crate::stage::{StageEngine, StageError, StageStatus};
use crate::validator::{CodeSource, GitSource, Verdict};

/// Lines of code shown around each cited span.
const CONTEXT_LINES: u32 = 3;
/// Most lines of code shown for one component.
pub const MAX_EXCERPT_LINES: usize = 160;

#[derive(Debug)]
pub enum EnrichError {
    Context(ContextError),
    Graph(String),
    Code(CodeStageError),
    Stage(StageError),
    /// The run's cost cap was reached: the stage is failed with reason `cost_cap` and can be
    /// resumed once the cap is raised.
    CostCap,
    /// A component's answer did not validate even after the repair, or the call failed. R11: the
    /// stage fails; the facts it wrote are rejected and it can be run again.
    InvalidOutput(Vec<(String, String)>),
    /// There is no skill for the code stage (a build problem, not a runtime one).
    Skill(String),
}

impl fmt::Display for EnrichError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Context(e) => write!(f, "{e}"),
            Self::Graph(m) => write!(f, "graph: {m}"),
            Self::Code(e) => write!(f, "{e}"),
            Self::Stage(e) => write!(f, "{e}"),
            Self::CostCap => f.write_str(
                "cost cap reached: the stage is failed and can be resumed after the cap is raised",
            ),
            Self::InvalidOutput(v) => write!(
                f,
                "the model's answer was unusable for {} component(s), first: {}",
                v.len(),
                v.first()
                    .map_or(String::new(), |(c, r)| format!("{c}: {r}"))
            ),
            Self::Skill(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for EnrichError {}

impl From<CodeStageError> for EnrichError {
    fn from(e: CodeStageError) -> Self {
        Self::Code(e)
    }
}

impl From<StageError> for EnrichError {
    fn from(e: StageError) -> Self {
        Self::Stage(e)
    }
}

/// A finding that could not be written, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    pub component: String,
    pub reason: String,
}

/// What enrichment did.
#[derive(Debug, Clone, Default)]
pub struct EnrichReport {
    /// Components on the journey that were asked about.
    pub components: usize,
    /// Rules written (all `proposed` until the validator has looked at them).
    pub proposed: usize,
    pub rejected: Vec<Rejected>,
    /// Components whose answer never validated against the schema (after the repair), or whose
    /// call failed: `(component, reason)`.
    pub failed: Vec<(String, String)>,
}

/// What to ask, of whom, about what.
pub struct EnrichConfig<'a> {
    pub engine: &'a StageEngine,
    pub journey: &'a Id,
    /// A provider that meters and enforces the cost cap (`llm::meter::Metered`) in a real run.
    pub provider: &'a dyn Provider,
    pub model: &'a str,
    /// Built from `ProviderKeys::redactor()` (R12).
    pub redactor: &'a Redactor,
    pub code: &'a dyn CodeSource,
    /// The commit the facts cite and the code is read at.
    pub commit: &'a str,
    pub now: i64,
    pub budget_tokens: usize,
    pub tally: &'a ValidityTally,
    /// Places the repository scan found secrets: `(file, first line, last line)`. These lines are
    /// withheld from the excerpt (R12), on top of the redactor.
    pub secret_lines: &'a [(String, u32, u32)],
    /// Most lines of code shown for one component ([`MAX_EXCERPT_LINES`] in a real run).
    pub max_excerpt_lines: usize,
}

/// Most findings taken from one component's answer; the rest are reported as rejected.
const MAX_FINDINGS: usize = 20;
/// Longest summary kept, in characters.
const MAX_SUMMARY: usize = 400;

fn snake(rule: RuleKind) -> &'static str {
    match rule {
        RuleKind::Timeout => "timeout",
        RuleKind::Retry => "retry",
        RuleKind::Fallback => "fallback",
        RuleKind::ErrorHandling => "error_handling",
        RuleKind::Business => "business_rule",
    }
}

fn parse<T: serde::de::DeserializeOwned>(body: &Value) -> Option<T> {
    serde_json::from_value(body.clone()).ok()
}

/// The code a component's facts cite, as numbered lines around each cited span, read at the commit.
fn excerpt(
    cfg: &EnrichConfig<'_>,
    spans: &[(String, u32, u32)],
) -> (String, Vec<(String, u32, u32)>) {
    // Merge overlapping spans per file.
    let mut per_file: BTreeMap<&str, Vec<(u32, u32)>> = BTreeMap::new();
    for (file, a, b) in spans {
        per_file.entry(file.as_str()).or_default().push((
            a.saturating_sub(CONTEXT_LINES).max(1),
            b.saturating_add(CONTEXT_LINES),
        ));
    }
    let mut out = String::new();
    let mut shown = 0usize;
    let mut ranges_shown: Vec<(String, u32, u32)> = Vec::new();
    for (file, mut ranges) in per_file {
        ranges.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::new();
        for (a, b) in ranges {
            match merged.last_mut() {
                Some(last) if a <= last.1.saturating_add(1) => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        let Ok(Some(text)) = cfg.code.file_at(cfg.commit, file) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        // Only lines that are really in the prompt count as shown: a run ends at a withheld line
        // and at the size limit, and each run has its own header.
        let flush = |out: &mut String,
                     shown_ranges: &mut Vec<(String, u32, u32)>,
                     run: &mut Vec<(usize, &str)>| {
            if let (Some(first), Some(last)) = (run.first(), run.last()) {
                out.push_str(&format!("--- {file} lines {}-{} ---\n", first.0, last.0));
                shown_ranges.push((file.to_owned(), first.0 as u32, last.0 as u32));
                for (n, t) in run.iter() {
                    out.push_str(&format!("{n}: {t}\n"));
                }
            }
            run.clear();
        };
        for (a, b) in merged {
            let end = (b as usize).min(lines.len());
            let mut run: Vec<(usize, &str)> = Vec::new();
            for n in a as usize..=end {
                if shown >= cfg.max_excerpt_lines {
                    break;
                }
                let withheld = cfg
                    .secret_lines
                    .iter()
                    .any(|(f, x, y)| f == file && (*x..=*y).contains(&(n as u32)));
                if withheld {
                    flush(&mut out, &mut ranges_shown, &mut run);
                    out.push_str(&format!("{n}: [line withheld: it holds a secret]\n"));
                } else {
                    run.push((n, lines[n - 1]));
                    shown += 1;
                }
            }
            flush(&mut out, &mut ranges_shown, &mut run);
        }
    }
    (out, ranges_shown)
}

/// Ask the model about every component on the journey and turn its answers into proposed facts.
/// Nothing is written to the graph here.
pub fn propose(cfg: &EnrichConfig<'_>) -> Result<(Batch, EnrichReport), EnrichError> {
    let skill = skill_for(Stage::Code)
        .map_err(|e| EnrichError::Skill(e.to_string()))?
        .ok_or_else(|| EnrichError::Skill("the code stage has no skill file".into()))?;
    let schema = skill.output_schema();
    let graph = cfg.engine.graph();

    let facts = journey_facts(graph.as_ref(), cfg.journey)
        .map_err(|e| EnrichError::Graph(e.to_string()))?;
    // Evidence nodes are not in a journey's subgraph, so they are looked up among the readable facts.
    let evidence: BTreeMap<String, Evidence> = readable_facts(graph.as_ref())
        .map_err(|e| EnrichError::Graph(e.to_string()))?
        .into_iter()
        .filter_map(|f| match f {
            StoredFact::Node(n) if n.kind == NodeKind::Evidence => {
                parse::<Evidence>(&n.body).map(|e| (n.id.as_str().to_owned(), e))
            }
            _ => None,
        })
        .collect();
    let code_span = |ev_ref: &str| -> Option<(String, u32, u32)> {
        match &evidence.get(ev_ref)?.locator {
            EvidenceLocator::Code {
                file,
                line_start,
                line_end,
                ..
            } => Some((file.clone(), *line_start, *line_end)),
            _ => None,
        }
    };

    let mut components: Vec<(NodeRecord, Component)> = Vec::new();
    let mut rules: Vec<Rule> = Vec::new();
    let mut calls: Vec<EdgeRecord> = Vec::new();
    for f in facts {
        match f {
            StoredFact::Node(n) if n.kind == NodeKind::Component => {
                if let Some(c) = parse::<Component>(&n.body) {
                    components.push((n, c));
                }
            }
            StoredFact::Node(n) if n.kind == NodeKind::Rule => {
                if let Some(r) = parse::<Rule>(&n.body) {
                    rules.push(r);
                }
            }
            StoredFact::Edge(e) if e.kind == EdgeKind::Calls => calls.push(e),
            _ => {}
        }
    }
    components.sort_by(|a, b| a.0.id.cmp(&b.0.id));

    let mut report = EnrichReport {
        components: components.len(),
        ..EnrichReport::default()
    };
    let mut nodes: BTreeMap<Id, NodeRecord> = BTreeMap::new();
    let mut edges: Vec<EdgeRecord> = Vec::new();
    let known: BTreeSet<&str> = components.iter().map(|(n, _)| n.id.as_str()).collect();

    for (node, comp) in &components {
        let cid = node.id.as_str();
        let own_rules: Vec<&Rule> = rules.iter().filter(|r| r.component_id == comp.id).collect();
        // The component as the extractor saw it.
        let mut text = format!(
            "component: {cid}\nname: {}\nservice: {}\nkind: {:?}\n",
            comp.name,
            comp.service_id.as_str(),
            comp.kind
        );
        for e in calls.iter().filter(|e| e.from == comp.id) {
            let c: Option<sre_core::Calls> = parse(&e.body);
            if let Some(c) = c {
                text.push_str(&format!(
                    "outbound: -> {} protocol={} mode={:?} timeout_ms={} retries={}\n",
                    c.to.as_str(),
                    c.protocol,
                    c.mode,
                    c.timeout_ms
                        .map_or("none found".to_owned(), |v| v.to_string()),
                    c.retries.map_or("none found".to_owned(), |v| v.to_string()),
                ));
            }
        }
        let mut spans: Vec<(String, u32, u32)> = Vec::new();
        spans.extend(code_span(comp.envelope.evidence_ref.as_str()));
        text.push_str("extracted behaviour:\n");
        for r in &own_rules {
            let cited = code_span(r.envelope.evidence_ref.as_str());
            text.push_str(&format!(
                "- [{}] {}{}\n",
                snake(r.kind),
                r.statement,
                cited
                    .as_ref()
                    .map_or(String::new(), |(f, a, b)| format!(" (cited {f}:{a}-{b})"))
            ));
            spans.extend(cited);
        }
        if own_rules.is_empty() {
            text.push_str("- nothing extracted\n");
        }
        let (code, shown_ranges) = excerpt(cfg, &spans);

        let preamble = format!(
            "You are an SRE assistant. Describe the reliability-relevant behaviour of ONE component, `{cid}`, \
             from the data below. Use `{cid}` as `component` in every finding. Cite only lines shown in `code_excerpt`, \
             with a symbol that appears on those lines. Say nothing the code does not show."
        );
        let inputs = [
            ("component", text.as_str()),
            ("code_excerpt", code.as_str()),
        ];
        let ctx = build_context(&ContextRequest {
            graph: graph.as_ref(),
            journey: cfg.journey,
            stage: Stage::Code,
            preamble: &preamble,
            inputs: &inputs,
            budget_tokens: cfg.budget_tokens,
            redactor: cfg.redactor,
        })
        .map_err(EnrichError::Context)?;
        let request = ChatRequest::new(cfg.model, ctx.system, ctx.user);

        let answer = match run_structured(
            cfg.provider,
            cfg.redactor,
            Stage::Code,
            request,
            &schema,
            cfg.tally,
        ) {
            Ok(a) => a,
            Err(StructuredError::Provider {
                error: ProviderError::CostCap { .. },
                ..
            }) => {
                return Err(EnrichError::CostCap);
            }
            Err(e) => {
                report.failed.push((cid.to_owned(), e.reason()));
                continue; // the stage fails after every component has been tried (R11)
            }
        };

        let findings = answer.value["findings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut taken = 0usize;
        for f in findings {
            let reject = |report: &mut EnrichReport, why: String| {
                report.rejected.push(Rejected {
                    component: cid.to_owned(),
                    reason: why,
                });
            };
            if taken >= MAX_FINDINGS {
                reject(
                    &mut report,
                    format!("more than {MAX_FINDINGS} findings; the rest are ignored"),
                );
                continue;
            }
            let named = f["component"].as_str().unwrap_or("");
            if named != cid || !known.contains(named) {
                report.rejected.push(Rejected {
                    component: named.to_owned(),
                    reason: format!("the model was asked about {cid} but named `{named}`"),
                });
                continue;
            }
            let (Some(file), Some(a), Some(b)) = (
                f["file"].as_str(),
                f["line_start"].as_u64().and_then(|v| u32::try_from(v).ok()),
                f["line_end"].as_u64().and_then(|v| u32::try_from(v).ok()),
            ) else {
                reject(
                    &mut report,
                    "the citation has no usable file or lines".into(),
                );
                continue;
            };
            // The citation must lie inside code the model was shown for this component. The
            // validator proves a symbol is on the lines; this proves the lines are about this
            // component's call.
            if b < a
                || !shown_ranges
                    .iter()
                    .any(|(sf, x, y)| sf == file && a >= *x && b <= *y)
            {
                reject(
                    &mut report,
                    format!("{file}:{a}-{b} is not within the code shown for {cid}"),
                );
                continue;
            }
            let kind = match f["kind"].as_str().unwrap_or("") {
                "timeout" => RuleKind::Timeout,
                "retry" => RuleKind::Retry,
                "fallback" => RuleKind::Fallback,
                _ => RuleKind::Business,
            };
            let summary: String = f["summary"]
                .as_str()
                .unwrap_or("")
                .trim()
                .chars()
                .take(MAX_SUMMARY)
                .collect();
            let summary = summary.as_str();
            let statement = match f["on_failure"].as_str() {
                Some("propagates") => {
                    format!("{summary} (if the call fails, the caller fails too)")
                }
                Some("degrades") => {
                    format!("{summary} (if the call fails, the caller carries on with less)")
                }
                _ => summary.to_owned(),
            };
            let symbol = f["symbol"].as_str().map(|s| cfg.redactor.redact(s));
            let confidence = f["confidence"].as_f64().unwrap_or(0.5).clamp(0.0, 1.0);
            let key = format!(
                "{file}:{a}:{b}:{kind:?}:{}:{summary}:{}",
                f["symbol"].as_str().unwrap_or(""),
                f["on_failure"].as_str().unwrap_or("")
            );
            let base = format!(
                "{}.{}",
                safe(cid.trim_start_matches("component:")),
                short_hash(&key)
            );
            let (Ok(rid), Ok(eid)) = (
                Id::new(format!("rule:llm:{base}")),
                Id::new(format!("evidence:rule:llm:{base}")),
            ) else {
                reject(&mut report, "the rule's id could not be formed".into());
                continue;
            };
            if nodes.contains_key(&rid) {
                reject(&mut report, "the same finding twice".into());
                continue;
            }
            let envelope = |evidence: &Id| -> Option<FactEnvelope> {
                Some(
                    FactEnvelope::new(
                        Source::Llm,
                        Confidence::new(confidence).ok()?,
                        EvidenceRef::new(evidence.as_str()).ok()?,
                        Stage::Code,
                        Timestamp(cfg.now),
                    )
                    .with_commit(cfg.commit),
                )
            };
            let (Some(ev_env), Some(rule_env), Some(has_env)) =
                (envelope(&eid), envelope(&eid), envelope(&eid))
            else {
                reject(&mut report, "the confidence is out of range".into());
                continue;
            };
            let ev = Evidence {
                id: eid.clone(),
                locator: EvidenceLocator::Code {
                    file: file.to_owned(),
                    line_start: a,
                    line_end: b,
                    symbol,
                },
                envelope: ev_env,
            };
            let rule = Rule {
                id: rid.clone(),
                component_id: comp.id.clone(),
                kind,
                statement: cfg.redactor.redact(&statement),
                envelope: rule_env,
            };
            let has = Has {
                from: comp.id.clone(),
                to: rid.clone(),
                envelope: has_env,
            };
            if let (Ok(en), Ok(rn), Ok(he)) = (
                NodeRecord::new(NodeKind::Evidence, &eid, &ev),
                NodeRecord::new(NodeKind::Rule, &rid, &rule),
                EdgeRecord::new(EdgeKind::Has, &comp.id, &rid, &has),
            ) {
                nodes.insert(eid, en);
                nodes.insert(rid, rn);
                edges.push(he);
                report.proposed += 1;
                taken += 1;
            } else {
                reject(&mut report, "the finding could not be encoded".into());
            }
        }
    }
    if !report.failed.is_empty() {
        return Err(EnrichError::InvalidOutput(report.failed));
    }
    Ok((
        Batch {
            nodes: nodes.into_values().collect(),
            edges,
        },
        report,
    ))
}

/// How much of a stage's output has a verified citation (DESIGN 7, "evidence coverage").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Coverage {
    /// Facts of the stage (evidence nodes themselves are not counted).
    pub total: usize,
    pub verified: usize,
    /// The same, for the facts the model proposed.
    pub llm_total: usize,
    pub llm_verified: usize,
}

impl Coverage {
    pub fn ratio(self) -> Option<f64> {
        (self.total > 0).then(|| self.verified as f64 / self.total as f64)
    }
    pub fn llm_ratio(self) -> Option<f64> {
        (self.llm_total > 0).then(|| self.llm_verified as f64 / self.llm_total as f64)
    }
}

/// Count, among the facts a stage wrote, those with a verified (or approved) citation.
pub fn evidence_coverage(
    engine: &StageEngine,
    run_id: &str,
    stage: Stage,
) -> Result<Coverage, StageError> {
    let mut c = Coverage::default();
    for key in engine.intent_keys(run_id, stage)? {
        let (status, body, is_evidence) = match &key {
            graph::FactKey::Node(id) => match engine.graph().get_node(id)? {
                Some(n) => (n.status, n.body, n.kind == NodeKind::Evidence),
                None => continue,
            },
            graph::FactKey::Edge(k) => match engine.graph().get_edge(k)? {
                Some(e) => (e.status, e.body, false),
                None => continue,
            },
        };
        if is_evidence || matches!(status, Status::Rejected) {
            continue;
        }
        let good = matches!(status, Status::Verified | Status::Approved);
        c.total += 1;
        c.verified += usize::from(good);
        if body["envelope"]["source"] == "llm" {
            c.llm_total += 1;
            c.llm_verified += usize::from(good);
        }
    }
    Ok(c)
}

/// The whole code stage with the model's part: see the module docs.
#[derive(Debug, Clone, Default)]
pub struct CodeStageReport {
    pub extraction: CodeReport,
    pub enrichment: EnrichReport,
    /// Facts whose citation did not check out, with why; they stay `proposed` and visible.
    pub unverified: Vec<(String, String)>,
    pub coverage: Coverage,
}

/// Extract (S4.2), validate, ask the model (S4.3), validate, complete: one stage, written in steps.
#[allow(clippy::too_many_arguments)]
pub fn run_code_stage_with_enrichment(
    engine: &StageEngine,
    run_id: &str,
    repo: &Path,
    scan: &RepoScan,
    journey: &Id,
    provider: &dyn Provider,
    model: &str,
    redactor: &Redactor,
    budget_tokens: usize,
    now: i64,
) -> Result<CodeStageReport, EnrichError> {
    let dirty_now = ingest::repo::is_dirty(repo).map_err(|e| {
        EnrichError::Code(CodeStageError::Io {
            path: repo.display().to_string(),
            message: e.to_string(),
        })
    })?;
    if scan.dirty || dirty_now {
        return Err(CodeStageError::DirtyCheckout {
            commit: scan.commit.clone(),
        }
        .into());
    }
    let extracted = extract_repo(repo, scan)?;
    engine.start(run_id, Stage::Code, now)?;
    let step = || -> Result<CodeStageReport, EnrichError> {
        let graph = engine.graph().clone();
        let exists = |name: &str| {
            Id::new(format!("service:{name}"))
                .ok()
                .is_some_and(|id| graph.get_node(&id).ok().flatten().is_some())
        };
        let (batch, mut extraction) = build(scan, &extracted.findings, &exists, Timestamp(now));
        extraction.skipped_files = extracted.skipped.clone();
        engine.append(run_id, Stage::Code, &batch, now)?;

        // The extractor's facts are checked before the model reads them (R4: only verified or
        // approved facts are read).
        let git = GitSource::new(repo);
        engine.validate_stage(run_id, Stage::Code, &git, now)?;

        let secret_lines: Vec<(String, u32, u32)> = scan
            .secrets
            .iter()
            .map(|x| {
                (
                    x.file.clone(),
                    u32::try_from(x.line).unwrap_or(u32::MAX),
                    u32::try_from(x.end_line).unwrap_or(u32::MAX),
                )
            })
            .collect();
        let tally = ValidityTally::default();
        let (llm_batch, enrichment) = propose(&EnrichConfig {
            engine,
            journey,
            provider,
            model,
            redactor,
            code: &git,
            commit: &scan.commit,
            now,
            budget_tokens,
            tally: &tally,
            secret_lines: &secret_lines,
            max_excerpt_lines: MAX_EXCERPT_LINES,
        })?;
        engine.append(run_id, Stage::Code, &llm_batch, now)?;
        let results = engine.validate_stage(run_id, Stage::Code, &git, now)?;
        let unverified = results
            .into_iter()
            .filter_map(|r| match r.verdict {
                Verdict::Unverified { reason } => Some((r.fact.to_string(), reason)),
                _ => None,
            })
            .collect();
        engine.complete(run_id, Stage::Code, &Batch::default(), now)?;
        let coverage = evidence_coverage(engine, run_id, Stage::Code)?;
        Ok(CodeStageReport {
            extraction,
            enrichment,
            unverified,
            coverage,
        })
    };
    match step() {
        Ok(r) => Ok(r),
        Err(e) => {
            // A stage that stops half way is failed (its facts rejected), with the reason when it
            // is one the user can act on, so it can be run again.
            let reason = match &e {
                EnrichError::CostCap => "cost_cap".to_owned(),
                other => format!("enrichment_failed: {other}"),
            };
            // `append` and `complete` may already have failed the stage themselves; failing it
            // twice would hide the real cause behind an illegal transition.
            let running = engine
                .status(run_id, Stage::Code)
                .is_ok_and(|st| st.status == StageStatus::Running);
            if !running {
                return Err(e);
            }
            match engine.fail(run_id, Stage::Code, &reason, now) {
                Ok(()) => Err(e),
                Err(f) => Err(EnrichError::Stage(f)),
            }
        }
    }
}
