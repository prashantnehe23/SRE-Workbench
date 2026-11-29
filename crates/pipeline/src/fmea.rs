//! FMEA generation and scoring (S6.2, stage 5): failure modes of the critical components, scored
//! for severity, occurrence and detection.
//!
//! * **Which components (R3, R4).** Those of services labelled critical (the score's label, or a
//!   person's override once it is `verified` or `approved`), read from `verified` or `approved` facts
//!   only. The failure modes offered for each come from the catalogue (S6.1) by component type.
//! * **Rules first (R3).** Where evidence exists a rule sets a minimum, which the model cannot go
//!   below (`config/fmea.json`): critical and synchronous gives severity at least 8; no timeout
//!   configured on a call raises occurrence for its `timeout` and `slow` modes; no span on the path
//!   gives detection at least 8. A score a rule bounds is marked `rule`; the rest are `model`, with
//!   the model's written rationale.
//! * **The model proposes (R2, R11).** It is asked about one component at a time, with the evidence
//!   it may cite by id. Its answer must match the stage's schema (one repair); it can cite only
//!   evidence it was given; each failure mode is written `proposed`, `source = llm`, citing that
//!   evidence, and the validator (S2.9) then checks the cited code. A failure mode whose evidence
//!   does not hold stays `proposed` and visible.
//! * **RPN** is `core::rpn`, computed on read, not stored.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use graph::{Batch, EdgeKind, EdgeRecord, NodeKind, NodeRecord, StoredFact};
use llm::provider::{ChatRequest, Provider, ProviderError};
use llm::structured::{StructuredError, ValidityTally, run_structured};
use serde::Deserialize;
use serde_json::Value;
use sre_core::catalogue::{CatalogueEntry, find, for_kind};
use sre_core::redact::Redactor;
use sre_core::{
    Component, ComponentKind, Confidence, CriticalityLabel, EvidenceRef, FactEnvelope, FailureMode,
    Has, Id, Score, ScoreSource, ScoreSources, Source, Stage, Status, SupportedBy, Tenet,
    Timestamp,
};

use crate::code_stage::{safe, short_hash};
use crate::context::{ContextError, ContextRequest, build as build_context};
use crate::criticality::CriticalityConfig;
use crate::gate::readable_facts;
use crate::projection::ProjectionConfig;
use crate::service_view::rank;
use crate::skills::skill_for;
use crate::stage::{StageEngine, StageError, StageStatus};
use crate::validator::CodeSource;

const BUNDLED: &str = include_str!("../../../config/fmea.json");
/// Most failure modes taken from one component's answer.
const MAX_PER_COMPONENT: usize = 20;
/// Longest cause, effect, name or rationale kept, in characters.
const MAX_TEXT: usize = 600;

#[derive(Debug)]
pub enum FmeaError {
    Config(String),
    Context(ContextError),
    Graph(String),
    Stage(StageError),
    Query(String),
    /// The cost cap was reached; the stage is failed with reason `cost_cap` and can be resumed.
    CostCap,
    /// A component's answer did not validate even after the repair, or its call failed (R11).
    InvalidOutput(Vec<(String, String)>),
    Skill(String),
    /// An edit is not acceptable (a score outside 1 to 10, nothing to change, no name).
    Invalid(String),
    /// The FMEA stage is not awaiting approval, so scores cannot be edited.
    NotEditable(StageStatus),
    NotFound(String),
}

impl fmt::Display for FmeaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(m) => write!(f, "fmea config: {m}"),
            Self::Invalid(m) => write!(f, "{m}"),
            Self::NotEditable(s) => write!(
                f,
                "the FMEA stage is {}, not awaiting approval, so scores cannot be edited",
                s.as_str()
            ),
            Self::NotFound(id) => write!(f, "failure mode `{id}` does not exist"),
            Self::Context(e) => write!(f, "{e}"),
            Self::Graph(m) | Self::Query(m) | Self::Skill(m) => write!(f, "{m}"),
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
        }
    }
}

impl std::error::Error for FmeaError {}

impl From<StageError> for FmeaError {
    fn from(e: StageError) -> Self {
        Self::Stage(e)
    }
}

/// The minimums the rules set. See `config/fmea.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FmeaConfig {
    pub severity_when_critical_and_synchronous: Score,
    pub occurrence_when_no_timeout: Score,
    pub detection_when_not_observed: Score,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    #[allow(dead_code)]
    note: Option<String>,
    severity_when_critical_and_synchronous: u8,
    occurrence_when_no_timeout: u8,
    detection_when_not_observed: u8,
}

impl Default for FmeaConfig {
    /// The shipped defaults; a test checks they equal `config/fmea.json`.
    fn default() -> Self {
        Self {
            severity_when_critical_and_synchronous: Score::clamped(8),
            occurrence_when_no_timeout: Score::clamped(6),
            detection_when_not_observed: Score::clamped(8),
        }
    }
}

impl FmeaConfig {
    pub fn from_json(text: &str) -> Result<Self, FmeaError> {
        let raw: RawConfig =
            serde_json::from_str(text).map_err(|e| FmeaError::Config(e.to_string()))?;
        let score = |v: u8, what: &str| {
            Score::new(v).map_err(|_| FmeaError::Config(format!("{what} must be from 1 to 10")))
        };
        Ok(Self {
            severity_when_critical_and_synchronous: score(
                raw.severity_when_critical_and_synchronous,
                "severity_when_critical_and_synchronous",
            )?,
            occurrence_when_no_timeout: score(
                raw.occurrence_when_no_timeout,
                "occurrence_when_no_timeout",
            )?,
            detection_when_not_observed: score(
                raw.detection_when_not_observed,
                "detection_when_not_observed",
            )?,
        })
    }

    pub fn bundled() -> Result<Self, FmeaError> {
        Self::from_json(BUNDLED)
    }
}

/// A finding that could not be written, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    pub component: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct FmeaReport {
    /// Components of critical services that the model was asked about.
    pub components: usize,
    pub proposed: usize,
    pub rejected: Vec<Rejected>,
    /// Facts whose cited evidence did not check out, with why; they stay `proposed`.
    pub unverified: Vec<(String, String)>,
}

/// What to ask, of whom, about what.
pub struct FmeaRun<'a> {
    pub engine: &'a StageEngine,
    pub run_id: &'a str,
    pub journey: &'a Id,
    pub provider: &'a dyn Provider,
    pub model: &'a str,
    pub redactor: &'a Redactor,
    pub code: &'a dyn CodeSource,
    /// The commit the code facts cite.
    pub commit: &'a str,
    pub now: i64,
    pub budget_tokens: usize,
    pub tally: &'a ValidityTally,
    pub config: FmeaConfig,
}

fn parse<T: serde::de::DeserializeOwned>(body: &Value) -> Option<T> {
    serde_json::from_value(body.clone()).ok()
}

fn evidence_ref(body: &Value) -> Option<String> {
    body.pointer("/envelope/evidence_ref")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn kind_word(k: ComponentKind) -> &'static str {
    match k {
        ComponentKind::SynchronousCall => "synchronous_call",
        ComponentKind::Queue => "queue",
        ComponentKind::Datastore => "datastore",
        ComponentKind::Compute => "compute",
        ComponentKind::DataPipeline => "data_pipeline",
    }
}

fn text(s: &str, redactor: &Redactor) -> String {
    redactor
        .redact(s.trim())
        .trim()
        .chars()
        .take(MAX_TEXT)
        .collect()
}

/// A catalogue entry for which "no timeout" matters.
fn is_timeout_mode(e: &CatalogueEntry) -> bool {
    matches!(e.id.as_str(), "sync_call.timeout" | "sync_call.slow")
}

struct Facts {
    components: BTreeMap<String, (NodeRecord, Component)>,
    /// component id -> (rule statement, evidence id)
    rules: BTreeMap<String, Vec<(String, String)>>,
    /// component id -> outbound call edges
    calls: BTreeMap<String, Vec<EdgeRecord>>,
    /// Evidence ids that are readable.
    evidence: BTreeSet<String>,
    /// Service-to-service CALLS edges seen in traces: `(from, to, is_async)`.
    traced: BTreeSet<(String, String, bool)>,
}

fn read_facts(engine: &StageEngine) -> Result<Facts, FmeaError> {
    let mut f = Facts {
        components: BTreeMap::new(),
        rules: BTreeMap::new(),
        calls: BTreeMap::new(),
        evidence: BTreeSet::new(),
        traced: BTreeSet::new(),
    };
    for fact in
        readable_facts(engine.graph().as_ref()).map_err(|e| FmeaError::Graph(e.to_string()))?
    {
        match fact {
            StoredFact::Node(n) if n.kind == NodeKind::Component => {
                if let Some(c) = parse::<Component>(&n.body) {
                    f.components.insert(n.id.as_str().to_owned(), (n, c));
                }
            }
            StoredFact::Node(n) if n.kind == NodeKind::Rule => {
                if let (Some(c), Some(ev)) = (
                    n.body.get("component_id").and_then(Value::as_str),
                    evidence_ref(&n.body),
                ) {
                    let st = n
                        .body
                        .get("statement")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    f.rules
                        .entry(c.to_owned())
                        .or_default()
                        .push((st.to_owned(), ev));
                }
            }
            StoredFact::Node(n) if n.kind == NodeKind::Evidence => {
                f.evidence.insert(n.id.as_str().to_owned());
            }
            StoredFact::Edge(e) if e.kind == EdgeKind::Calls => {
                if e.from.as_str().starts_with("component:") {
                    f.calls
                        .entry(e.from.as_str().to_owned())
                        .or_default()
                        .push(e);
                } else if e.body.pointer("/envelope/source").and_then(Value::as_str)
                    == Some("trace")
                {
                    let is_async = e.body.get("mode").and_then(Value::as_str) == Some("async");
                    f.traced.insert((
                        e.from.as_str().to_owned(),
                        e.to.as_str().to_owned(),
                        is_async,
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(f)
}

/// Whether the traces show this component's part of the path (the rule for detection).
fn observed(c: &Component, calls: &[EdgeRecord], f: &Facts, journey_traces: u64) -> bool {
    match c.kind {
        ComponentKind::Compute | ComponentKind::Datastore | ComponentKind::DataPipeline => {
            journey_traces > 0
        }
        ComponentKind::SynchronousCall => calls.iter().any(|e| {
            f.traced.contains(&(
                c.service_id.as_str().to_owned(),
                e.to.as_str().to_owned(),
                false,
            ))
        }),
        // A queue publish is seen as an asynchronous edge from the producing service.
        ComponentKind::Queue => f
            .traced
            .iter()
            .any(|(from, _, is_async)| *is_async && from == c.service_id.as_str()),
    }
}

/// Ask the model about every component of a critical service and turn its answers into proposed
/// failure modes. Nothing is written to the graph here.
pub fn propose(cfg: &FmeaRun<'_>) -> Result<(Batch, FmeaReport), FmeaError> {
    let skill = skill_for(Stage::Fmea)
        .map_err(|e| FmeaError::Skill(e.to_string()))?
        .ok_or_else(|| FmeaError::Skill("the fmea stage has no skill file".into()))?;
    let schema = skill.output_schema();
    let graph = cfg.engine.graph();

    let journey_node = graph
        .get_node(cfg.journey)
        .map_err(|e| FmeaError::Graph(e.to_string()))?
        .ok_or_else(|| FmeaError::Graph("the journey is not in the graph".into()))?;
    let entry = journey_node
        .body
        .get("entry_point")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let ranked = {
        let conn = cfg.engine.conn()?;
        rank(
            graph.as_ref(),
            &conn,
            &entry,
            &ProjectionConfig::default(),
            &CriticalityConfig::default(),
        )
        .map_err(|e| FmeaError::Query(e.to_string()))?
    };
    // Critical services, by score. A person's override counts only once it is verified or approved (R4).
    let critical: Vec<(String, f64, u64)> = ranked
        .services
        .iter()
        .filter(|s| {
            let label = match &s.override_fact {
                Some(n) if matches!(n.status, Status::Verified | Status::Approved) => s.label,
                _ => s.computed_label,
            };
            label == CriticalityLabel::Critical
        })
        .map(|s| (s.node.id.as_str().to_owned(), s.scored.score, s.traces))
        .collect();

    let facts = read_facts(cfg.engine)?;
    let mut targets: Vec<(&NodeRecord, &Component, f64, u64)> = Vec::new();
    for (node, comp) in facts.components.values() {
        if let Some((_, score, traces)) = critical
            .iter()
            .find(|(id, _, _)| id == comp.service_id.as_str())
        {
            targets.push((node, comp, *score, *traces));
        }
    }
    targets.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.id.cmp(&b.0.id)));

    let mut report = FmeaReport {
        components: targets.len(),
        ..FmeaReport::default()
    };
    let mut nodes: BTreeMap<Id, NodeRecord> = BTreeMap::new();
    let mut edges: Vec<EdgeRecord> = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();

    for (node, comp, service_score, traces) in targets {
        let cid = node.id.as_str();
        let calls = facts.calls.get(cid).map(Vec::as_slice).unwrap_or_default();
        let rules = facts.rules.get(cid).map(Vec::as_slice).unwrap_or_default();

        // Evidence the model may cite: the component's own, its rules', its calls'.
        let mut allowed: BTreeSet<String> = BTreeSet::new();
        for ev in std::iter::once(comp.envelope.evidence_ref.as_str().to_owned())
            .chain(rules.iter().map(|(_, e)| e.clone()))
            .chain(calls.iter().filter_map(|e| evidence_ref(&e.body)))
        {
            if facts.evidence.contains(&ev) {
                allowed.insert(ev);
            }
        }
        if allowed.is_empty() {
            report.rejected.push(Rejected {
                component: cid.to_owned(),
                reason: "no verified evidence to cite, so nothing can be proposed".into(),
            });
            continue;
        }

        // Rules: what they set, where.
        let synchronous = match comp.kind {
            ComponentKind::SynchronousCall => calls
                .iter()
                .any(|e| e.body.get("mode").and_then(Value::as_str) == Some("sync")),
            ComponentKind::Compute => true, // a handler runs while its caller waits
            _ => false,
        };
        let severity_floor =
            synchronous.then_some(cfg.config.severity_when_critical_and_synchronous);
        let no_timeout = comp.kind == ComponentKind::SynchronousCall
            && !calls.is_empty()
            && calls
                .iter()
                .all(|e| e.body.get("timeout_ms").is_none_or(Value::is_null));
        let not_observed = !observed(comp, calls, &facts, traces);
        let detection_floor = not_observed.then_some(cfg.config.detection_when_not_observed);

        let mut body = format!(
            "component: {cid}\nname: {}\nservice: {} (criticality score {service_score:.2}, critical)\nkind: {}\n",
            comp.name,
            comp.service_id.as_str(),
            kind_word(comp.kind)
        );
        for e in calls {
            body.push_str(&format!(
                "outbound: -> {} protocol={} mode={} timeout_ms={} retries={}\n",
                e.to.as_str(),
                e.body
                    .get("protocol")
                    .and_then(Value::as_str)
                    .unwrap_or("?"),
                e.body.get("mode").and_then(Value::as_str).unwrap_or("?"),
                e.body
                    .get("timeout_ms")
                    .filter(|v| !v.is_null())
                    .map_or("none found".to_owned(), ToString::to_string),
                e.body
                    .get("retries")
                    .filter(|v| !v.is_null())
                    .map_or("none found".to_owned(), ToString::to_string),
            ));
        }
        body.push_str("extracted behaviour:\n");
        for (st, ev) in rules {
            body.push_str(&format!("- {st} (evidence {ev})\n"));
        }
        if rules.is_empty() {
            body.push_str("- nothing extracted\n");
        }
        body.push_str(&format!(
            "seen in traces: {}\n",
            if detection_floor.is_some() {
                "no"
            } else {
                "yes"
            }
        ));
        body.push_str("catalogue (keep the plausible ones):\n");
        let entries: Vec<&CatalogueEntry> = for_kind(comp.kind).collect();
        for e in &entries {
            body.push_str(&format!(
                "- {} | {} | {:?} | {}\n",
                e.id, e.name, e.tenet, e.description
            ));
        }
        body.push_str("minimum scores set by rules (never go below them):\n");
        if let Some(s) = severity_floor {
            body.push_str(&format!(
                "- severity >= {}: the service is critical and this is on the synchronous path\n",
                s.get()
            ));
        }
        if no_timeout {
            body.push_str(&format!(
                "- occurrence >= {} for sync_call.timeout and sync_call.slow: no timeout is configured on the call\n",
                cfg.config.occurrence_when_no_timeout.get()
            ));
        }
        if let Some(s) = detection_floor {
            body.push_str(&format!(
                "- detection >= {}: no span in the traces covers this part of the path\n",
                s.get()
            ));
        }
        body.push_str("evidence ids you may cite:\n");
        for ev in &allowed {
            body.push_str(&format!("- {ev}\n"));
        }

        let preamble = format!(
            "You are an SRE assistant doing a failure modes and effects analysis of ONE component, `{cid}`, \
             from the data below. Use `{cid}` as `component` in every failure mode. Cite only evidence ids \
             listed under `evidence ids you may cite`. Score 1 to 10, 10 worst."
        );
        let inputs = [("component", body.as_str())];
        let ctx = build_context(&ContextRequest {
            graph: graph.as_ref(),
            journey: cfg.journey,
            stage: Stage::Fmea,
            preamble: &preamble,
            inputs: &inputs,
            budget_tokens: cfg.budget_tokens,
            redactor: cfg.redactor,
        })
        .map_err(FmeaError::Context)?;
        let request = ChatRequest::new(cfg.model, ctx.system, ctx.user);
        let answer = match run_structured(
            cfg.provider,
            cfg.redactor,
            Stage::Fmea,
            request,
            &schema,
            cfg.tally,
        ) {
            Ok(a) => a,
            Err(StructuredError::Provider {
                error: ProviderError::CostCap { .. },
                ..
            }) => return Err(FmeaError::CostCap),
            Err(e) => {
                failed.push((cid.to_owned(), e.reason()));
                continue;
            }
        };

        let proposals = answer.value["failure_modes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut taken = 0usize;
        for p in proposals {
            let reject = |report: &mut FmeaReport, why: String| {
                report.rejected.push(Rejected {
                    component: cid.to_owned(),
                    reason: why,
                });
            };
            if taken >= MAX_PER_COMPONENT {
                reject(
                    &mut report,
                    format!("more than {MAX_PER_COMPONENT} failure modes; the rest are ignored"),
                );
                continue;
            }
            let named = p["component"].as_str().unwrap_or("");
            if named != cid {
                reject(
                    &mut report,
                    format!("the model was asked about {cid} but named `{named}`"),
                );
                continue;
            }
            let catalogue = match p["catalogue_id"].as_str() {
                Some(id) => match find(id).filter(|e| e.kind == comp.kind) {
                    Some(e) => Some(e),
                    None => {
                        reject(
                            &mut report,
                            format!(
                                "`{id}` is not a catalogue entry for a {} component",
                                kind_word(comp.kind)
                            ),
                        );
                        continue;
                    }
                },
                None => None,
            };
            let cited: Vec<String> = p["evidence"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            if cited.is_empty() || cited.iter().any(|c| !allowed.contains(c)) {
                reject(
                    &mut report,
                    "it cites evidence it was not given (or none), so it cannot be kept".into(),
                );
                continue;
            }
            let Some(name) = Some(text(p["name"].as_str().unwrap_or(""), cfg.redactor))
                .filter(|n| !n.is_empty())
            else {
                reject(&mut report, "it has no name".into());
                continue;
            };
            let model_score = |k: &str| {
                p[k].as_u64()
                    .and_then(|v| u8::try_from(v).ok())
                    .and_then(|v| Score::new(v).ok())
            };
            let (Some(ms), Some(mo), Some(md)) = (
                model_score("severity"),
                model_score("occurrence"),
                model_score("detection"),
            ) else {
                reject(&mut report, "a score is outside 1 to 10".into());
                continue;
            };
            let timeout_floor = (no_timeout && catalogue.is_some_and(is_timeout_mode))
                .then_some(cfg.config.occurrence_when_no_timeout);
            let apply = |model: Score, floor: Option<Score>| match floor {
                Some(f) => (model.max(f), ScoreSource::Rule),
                None => (model, ScoreSource::Model),
            };
            let (severity, s_src) = apply(ms, severity_floor);
            let (occurrence, o_src) = apply(mo, timeout_floor);
            let (detection, d_src) = apply(md, detection_floor);

            let mut notes: Vec<String> = Vec::new();
            if s_src == ScoreSource::Rule {
                notes.push("Severity is at least 8 by rule: the service is critical and this is on the synchronous path.".into());
            }
            if o_src == ScoreSource::Rule {
                notes.push(
                    "Occurrence is raised by rule: no timeout is configured on the call.".into(),
                );
            }
            if d_src == ScoreSource::Rule {
                notes.push("Detection is at least 8 by rule: no span in the traces covers this part of the path.".into());
            }
            let model_text = text(p["rationale"].as_str().unwrap_or(""), cfg.redactor);
            let rationale = [model_text]
                .into_iter()
                .chain(notes)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");

            let slug = catalogue.map_or_else(|| short_hash(&name), |e| safe(&e.id));
            let base = format!("{}.{slug}", safe(cid.trim_start_matches("component:")));
            let Ok(fid) = Id::new(format!("failure_mode:{base}")) else {
                reject(&mut report, "its id could not be formed".into());
                continue;
            };
            if nodes.contains_key(&fid) {
                reject(&mut report, "the same failure mode twice".into());
                continue;
            }
            let primary = cited[0].clone();
            let envelope = |ev: &str| -> Option<FactEnvelope> {
                Some(
                    FactEnvelope::new(
                        Source::Llm,
                        Confidence::new(0.6).ok()?,
                        EvidenceRef::new(ev).ok()?,
                        Stage::Fmea,
                        Timestamp(cfg.now),
                    )
                    .with_commit(cfg.commit),
                )
            };
            let tenet = catalogue.map_or_else(
                || {
                    p["tenet"]
                        .as_str()
                        .and_then(tenet_of)
                        .unwrap_or(Tenet::Availability)
                },
                |e| e.tenet,
            );
            let fm = FailureMode {
                id: fid.clone(),
                component_id: comp.id.clone(),
                catalogue_id: catalogue.map(|e| e.id.clone()),
                name,
                effect: text(p["effect"].as_str().unwrap_or(""), cfg.redactor),
                cause: text(p["cause"].as_str().unwrap_or(""), cfg.redactor),
                tenet,
                severity,
                occurrence,
                detection,
                score_sources: ScoreSources {
                    severity: s_src,
                    occurrence: o_src,
                    detection: d_src,
                },
                path_seen: !not_observed,
                rationale: (!rationale.is_empty()).then_some(rationale),
                envelope: match envelope(&primary) {
                    Some(e) => e,
                    None => {
                        reject(&mut report, "its evidence id is not usable".into());
                        continue;
                    }
                },
            };
            let mut produced: Vec<EdgeRecord> = Vec::new();
            let mut ok = true;
            if let Some(he) = envelope(&primary)
                && let Ok(has) = EdgeRecord::new(
                    EdgeKind::Has,
                    &comp.id,
                    &fid,
                    &Has {
                        from: comp.id.clone(),
                        to: fid.clone(),
                        envelope: he,
                    },
                )
            {
                produced.push(has);
            } else {
                ok = false;
            }
            for ev in &cited {
                let (Ok(eid), Some(env)) = (Id::new(ev.clone()), envelope(ev)) else {
                    ok = false;
                    break;
                };
                match EdgeRecord::new(
                    EdgeKind::SupportedBy,
                    &fid,
                    &eid,
                    &SupportedBy {
                        from: fid.clone(),
                        to: eid.clone(),
                        envelope: env,
                    },
                ) {
                    Ok(e) => produced.push(e),
                    Err(_) => ok = false,
                }
            }
            let Ok(node) = NodeRecord::new(NodeKind::FailureMode, &fid, &fm) else {
                reject(&mut report, "it could not be encoded".into());
                continue;
            };
            if !ok {
                reject(&mut report, "it could not be encoded".into());
                continue;
            }
            nodes.insert(fid, node);
            edges.extend(produced);
            report.proposed += 1;
            taken += 1;
        }
    }
    if !failed.is_empty() {
        return Err(FmeaError::InvalidOutput(failed));
    }
    Ok((
        Batch {
            nodes: nodes.into_values().collect(),
            edges,
        },
        report,
    ))
}

fn tenet_of(word: &str) -> Option<Tenet> {
    serde_json::from_value(Value::String(word.to_owned())).ok()
}

/// Run the FMEA stage: it may start once the service view is approved (R4); the model's proposals
/// are written, the validator checks what they cite, and the stage awaits approval.
pub fn run_fmea_stage(cfg: &FmeaRun<'_>) -> Result<FmeaReport, FmeaError> {
    let engine = cfg.engine;
    engine.ensure_can_start(cfg.run_id, Stage::Fmea)?;
    engine.start(cfg.run_id, Stage::Fmea, cfg.now)?;
    let step = || -> Result<FmeaReport, FmeaError> {
        let (batch, mut report) = propose(cfg)?;
        engine.append(cfg.run_id, Stage::Fmea, &batch, cfg.now)?;
        let results = engine.validate_stage(cfg.run_id, Stage::Fmea, cfg.code, cfg.now)?;
        report.unverified = results
            .into_iter()
            .filter_map(|r| match r.verdict {
                crate::validator::Verdict::Unverified { reason } => {
                    Some((r.fact.to_string(), reason))
                }
                _ => None,
            })
            .collect();
        engine.complete(cfg.run_id, Stage::Fmea, &Batch::default(), cfg.now)?;
        Ok(report)
    };
    match step() {
        Ok(r) => Ok(r),
        Err(e) => {
            let reason = match &e {
                FmeaError::CostCap => "cost_cap".to_owned(),
                other => format!("fmea_failed: {other}"),
            };
            let running = engine
                .status(cfg.run_id, Stage::Fmea)
                .is_ok_and(|s| s.status == StageStatus::Running);
            if !running {
                return Err(e);
            }
            match engine.fail(cfg.run_id, Stage::Fmea, &reason, cfg.now) {
                Ok(()) => Err(e),
                Err(f) => Err(FmeaError::Stage(f)),
            }
        }
    }
}

/// What a person changed: only the scores present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreEdit {
    pub severity: Option<u8>,
    pub occurrence: Option<u8>,
    pub detection: Option<u8>,
    /// Why, in the person's words. Required when the edit takes a failure mode off the catastrophic
    /// watchlist (severity 9 or more, lowered below 9); ignored otherwise.
    pub justification: Option<String>,
}

/// The result of an edit.
#[derive(Debug, Clone, PartialEq)]
pub struct EditedFailureMode {
    pub node: NodeRecord,
    /// `None` if the validator verified it again; otherwise why it is still `proposed`.
    pub unverified: Option<String>,
}

/// Edit the scores of one failure mode (S6.3). The edited scores become `human`, as does the fact
/// (confidence 1.0); the others keep their source. A person may score below a rule's minimum:
/// people decide. Only while the stage awaits approval, audited before the change, and the fact is
/// checked by the validator again, so a person's edit is `verified` only if its evidence holds (R2).
#[allow(clippy::too_many_arguments)]
pub fn edit_scores(
    engine: &StageEngine,
    run_id: &str,
    failure_mode: &Id,
    edit: &ScoreEdit,
    actor: &str,
    redactor: &Redactor,
    code: Option<&dyn CodeSource>,
    now: i64,
) -> Result<EditedFailureMode, FmeaError> {
    let actor: String = redactor
        .redact(actor.trim())
        .trim()
        .chars()
        .take(100)
        .collect();
    if actor.is_empty() {
        return Err(FmeaError::Invalid(
            "the person editing must be named, in at most 100 characters".into(),
        ));
    }
    let score = |v: Option<u8>, what: &str| -> Result<Option<Score>, FmeaError> {
        v.map(|n| {
            Score::new(n).map_err(|_| {
                FmeaError::Invalid(format!("{what} must be a whole number from 1 to 10"))
            })
        })
        .transpose()
    };
    let (sev, occ, det) = (
        score(edit.severity, "severity")?,
        score(edit.occurrence, "occurrence")?,
        score(edit.detection, "detection")?,
    );
    if sev.is_none() && occ.is_none() && det.is_none() {
        return Err(FmeaError::Invalid("there is no score to change".into()));
    }
    let _guard = engine.change_guard()?;
    let status = engine.status(run_id, Stage::Fmea)?.status;
    if status != StageStatus::AwaitingApproval {
        return Err(FmeaError::NotEditable(status));
    }
    let old = engine
        .graph()
        .get_node(failure_mode)
        .map_err(|e| FmeaError::Graph(e.to_string()))?
        .filter(|n| n.kind == NodeKind::FailureMode && n.status != Status::Rejected)
        .ok_or_else(|| FmeaError::NotFound(failure_mode.as_str().to_owned()))?;
    let listed = engine
        .intent_keys(run_id, Stage::Fmea)?
        .iter()
        .any(|k| matches!(k, graph::FactKey::Node(id) if id == failure_mode));
    if !listed {
        return Err(FmeaError::NotFound(failure_mode.as_str().to_owned()));
    }
    let mut fm: FailureMode = serde_json::from_value(old.body.clone())
        .map_err(|e| FmeaError::Graph(format!("the failure mode is unreadable: {e}")))?;
    // A catastrophic severity is not lowered without a stated reason (S6.3b).
    let justification: String = redactor
        .redact(edit.justification.as_deref().unwrap_or("").trim())
        .trim()
        .chars()
        .take(500)
        .collect();
    let takes_off_watchlist =
        sev.is_some_and(|new| sre_core::priority::lowers_watchlist_severity(fm.severity, new));
    if takes_off_watchlist
        && justification.chars().count() < sre_core::priority::MIN_DOWNGRADE_JUSTIFICATION_CHARS
    {
        return Err(FmeaError::Invalid(format!(
            "lowering a severity of {} or more below {} needs a written reason of at least {} characters",
            sre_core::priority::CATASTROPHIC_SEVERITY,
            sre_core::priority::CATASTROPHIC_SEVERITY,
            sre_core::priority::MIN_DOWNGRADE_JUSTIFICATION_CHARS
        )));
    }
    let old_severity = fm.severity.get();
    if let Some(s) = sev {
        fm.severity = s;
        fm.score_sources.severity = ScoreSource::Human;
    }
    if let Some(o) = occ {
        fm.occurrence = o;
        fm.score_sources.occurrence = ScoreSource::Human;
    }
    if let Some(d) = det {
        fm.detection = d;
        fm.score_sources.detection = ScoreSource::Human;
    }
    let note = if takes_off_watchlist {
        format!(
            "Scores edited by {actor}. Severity lowered from {old_severity} to {}: {justification}",
            fm.severity.get()
        )
    } else {
        format!("Scores edited by {actor}.")
    };
    fm.rationale = Some(match fm.rationale.take() {
        Some(r) if !r.is_empty() => format!("{r} {note}"),
        _ => note,
    });
    let mut envelope = FactEnvelope::new(
        Source::Human,
        Confidence::new(1.0).map_err(|e| FmeaError::Invalid(e.to_string()))?,
        fm.envelope.evidence_ref.clone(),
        Stage::Fmea,
        Timestamp(now),
    );
    if let Some(c) = &fm.envelope.commit {
        envelope = envelope.with_commit(c);
    }
    fm.envelope = envelope;
    let node = NodeRecord::new(NodeKind::FailureMode, failure_mode, &fm)
        .map_err(|e| FmeaError::Graph(e.to_string()))?;
    {
        let conn = engine.conn()?;
        conn.execute(
            "INSERT INTO audit_log (actor, action, object, before_json, after_json, at) VALUES (?1, 'edit_failure_mode_scores', ?2, ?3, ?4, ?5)",
            rusqlite::params![actor, failure_mode.as_str(), old.body.to_string(), node.body.to_string(), now],
        )
        .map_err(crate::stage::db("audit score edit"))?;
    }
    // Written `proposed`: only the validator makes it `verified` (R2).
    engine
        .graph()
        .upsert_node(&node)
        .map_err(|e| FmeaError::Graph(e.to_string()))?;
    let key = graph::FactKey::Node(failure_mode.clone());
    let unverified = match code {
        None => Some(
            "no repository is registered for this project, so the cited code could not be checked"
                .to_owned(),
        ),
        Some(code) => {
            match crate::validator::Validator::new(engine.graph().as_ref(), code, engine)
                .validate(&key)
                .map_err(|e| FmeaError::Graph(e.to_string()))?
                .verdict
            {
                crate::validator::Verdict::Verified => None,
                crate::validator::Verdict::Unverified { reason } => Some(reason),
                crate::validator::Verdict::Skipped { status } => {
                    Some(format!("not checked: it is {status:?}"))
                }
            }
        }
    };
    let stored = engine
        .graph()
        .get_node(failure_mode)
        .map_err(|e| FmeaError::Graph(e.to_string()))?
        .ok_or_else(|| FmeaError::NotFound(failure_mode.as_str().to_owned()))?;
    Ok(EditedFailureMode {
        node: stored,
        unverified,
    })
}
