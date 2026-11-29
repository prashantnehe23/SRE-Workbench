//! SLI proposal (S7.2, stage 6): service level indicators proposed from the journey and its most
//! urgent failure modes.
//!
//! * **What the model sees (R4, R10).** The journey, the menu of tenets for its kind (S7.1), the
//!   failure modes that are `verified` or `approved` and in the High or Critical band (the "top"
//!   failure modes), the components it may measure at, and the span names the store holds. Nothing
//!   `proposed` or `rejected` is read.
//! * **What is kept.** One to two boundary SLIs first, then at most three component SLIs (R9). Each
//!   must be on the journey kind's menu, be a ratio of good to valid events and never a percentile
//!   (R6: `core::sli_menu`), be measured at a component that is in the graph, and link at least one
//!   of the top failure modes it was offered. Anything else is rejected and reported, not repaired.
//!   With no boundary SLI left the stage fails.
//! * **Facts (R1, R2).** Each SLI is `proposed`, `source = llm`, with a `MEASURED_AT` edge to its
//!   component and a `DETECTS` edge to each failure mode it links. It cites the evidence of the first
//!   failure mode it links, which the validator checks. The model's rationale and its note on missing
//!   instrumentation are not stored: what telemetry exists is worked out from the store (S7.3).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use graph::{Batch, EdgeKind, EdgeRecord, NodeKind, NodeRecord, StoredFact};
use llm::provider::{ChatRequest, Provider, ProviderError};
use llm::structured::{StructuredError, ValidityTally, run_structured};
use serde_json::Value;
use sre_core::priority::Band;
use sre_core::redact::Redactor;
use sre_core::sli_menu::{menu_for, validate_proposal, validate_ratio};
use sre_core::{
    Component, Confidence, Detects, EvidenceRef, FactEnvelope, FailureMode, GoodEvents, Id,
    JourneyKind, MeasuredAt, Sli, SliScope, Source, Stage, Tenet, Threshold, Timestamp,
    ValidEvents, rpn,
};

use crate::code_stage::safe;
use crate::context::{ContextError, ContextRequest, build as build_context};
use crate::gate::readable_facts;
use crate::skills::skill_for;
use crate::stage::{StageEngine, StageError, StageStatus};
use crate::validator::{CodeSource, Verdict};

/// Most boundary SLIs kept (R9).
pub const MAX_BOUNDARY: usize = 2;
/// Most component SLIs kept (R9).
pub const MAX_COMPONENT: usize = 3;
/// Most failure modes, components and span names shown to the model.
const MAX_LISTED: usize = 40;
const MAX_SPANS: usize = 60;
const MAX_TEXT: usize = 600;

#[derive(Debug)]
pub enum SliError {
    Context(ContextError),
    Graph(String),
    Stage(StageError),
    Skill(String),
    /// The journey is missing or not readable, so there is nothing to propose for.
    NoJourney,
    /// The cost cap was reached; the stage is failed with reason `cost_cap` and can be resumed.
    CostCap,
    /// The answer did not validate even after the repair, or the call failed (R11).
    InvalidOutput(String),
    /// No boundary SLI survived validation: a journey needs at least one (R9).
    NoBoundary,
}

impl fmt::Display for SliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Context(e) => write!(f, "{e}"),
            Self::Graph(m) | Self::Skill(m) | Self::InvalidOutput(m) => write!(f, "{m}"),
            Self::Stage(e) => write!(f, "{e}"),
            Self::NoJourney => f.write_str("the journey is missing or is not verified or approved"),
            Self::CostCap => f.write_str(
                "cost cap reached: the stage is failed and can be resumed after the cap is raised",
            ),
            Self::NoBoundary => f.write_str(
                "no valid boundary SLI was proposed: a journey needs one or two SLIs at the point where the user meets the system before any component SLI",
            ),
        }
    }
}

impl std::error::Error for SliError {}

impl From<StageError> for SliError {
    fn from(e: StageError) -> Self {
        Self::Stage(e)
    }
}

/// A proposal that could not be kept, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    pub sli: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct SliReport {
    pub boundary: usize,
    pub component: usize,
    pub rejected: Vec<Rejected>,
    /// Facts whose cited evidence did not check out, with why; they stay `proposed`.
    pub unverified: Vec<(String, String)>,
}

/// What to ask, of whom, about what.
pub struct SliRun<'a> {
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
}

fn kind_word(k: JourneyKind) -> &'static str {
    match k {
        JourneyKind::RequestResponse => "request_response",
        JourneyKind::DataPipeline => "data_pipeline",
        JourneyKind::Storage => "storage",
    }
}

fn tenet_word(t: Tenet) -> String {
    serde_json::to_value(t)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn text(s: &str, redactor: &Redactor) -> String {
    redactor
        .redact(s.trim())
        .trim()
        .chars()
        .take(MAX_TEXT)
        .collect()
}

/// A failure mode that may be linked: readable and urgent.
struct Top {
    id: Id,
    evidence_ref: String,
    line: String,
    key: (Band, u16),
}

/// Propose SLIs from the journey and its top failure modes. Nothing is written to the graph here.
pub fn propose(cfg: &SliRun<'_>) -> Result<(Batch, SliReport), SliError> {
    let skill = skill_for(Stage::Sli)
        .map_err(|e| SliError::Skill(e.to_string()))?
        .ok_or_else(|| SliError::Skill("the sli stage has no skill file".into()))?;
    let schema = skill.output_schema();
    let graph = cfg.engine.graph();
    let facts = readable_facts(graph.as_ref()).map_err(|e| SliError::Graph(e.to_string()))?;

    // The journey, as a verified or approved fact.
    let journey = facts
        .iter()
        .find_map(|f| match f {
            StoredFact::Node(n) if n.kind == NodeKind::Journey && n.id == *cfg.journey => {
                Some(n.body.clone())
            }
            _ => None,
        })
        .ok_or(SliError::NoJourney)?;
    let kind: JourneyKind = serde_json::from_value(journey["kind"].clone())
        .map_err(|e| SliError::Graph(format!("the journey's kind is unreadable: {e}")))?;
    let entry = journey["entry_point"]
        .as_str()
        .unwrap_or_default()
        .to_owned();

    let mut components: BTreeMap<String, (Component, String)> = BTreeMap::new();
    let mut tops: Vec<Top> = Vec::new();
    for f in &facts {
        let StoredFact::Node(n) = f else { continue };
        match n.kind {
            NodeKind::Component => {
                if let Ok(c) = serde_json::from_value::<Component>(n.body.clone()) {
                    let line = format!(
                        "- {} | {} | {:?} | {}",
                        n.id.as_str(),
                        c.name,
                        c.kind,
                        c.service_id.as_str()
                    );
                    components.insert(n.id.as_str().to_owned(), (c, line));
                }
            }
            NodeKind::FailureMode => {
                if let Ok(fm) = serde_json::from_value::<FailureMode>(n.body.clone()) {
                    let p = fm.priority();
                    if p.band >= Band::High {
                        let number = rpn(fm.severity, fm.occurrence, fm.detection);
                        tops.push(Top {
                            id: n.id.clone(),
                            evidence_ref: fm.envelope.evidence_ref.as_str().to_owned(),
                            line: format!(
                                "- {} | {} | {} | {} | S{} O{} D{} | {} (RPN {number})",
                                n.id.as_str(),
                                fm.component_id.as_str(),
                                fm.name,
                                tenet_word(fm.tenet),
                                fm.severity.get(),
                                fm.occurrence.get(),
                                fm.detection.get(),
                                p.band
                            ),
                            key: (p.band, number),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    tops.sort_by(|a, b| b.key.cmp(&a.key).then_with(|| a.id.cmp(&b.id)));

    // The spans the store holds, for the services the journey touches.
    let mut services: BTreeSet<String> = components
        .values()
        .map(|(c, _)| {
            c.service_id
                .as_str()
                .trim_start_matches("service:")
                .to_owned()
        })
        .collect();
    if let Some(s) = entry.split_whitespace().next() {
        services.insert(s.to_owned());
    }
    let inventory: Vec<String> = {
        let conn = cfg.engine.conn()?;
        let mut st = conn
            .prepare("SELECT service, name, kind, COUNT(*) FROM spans GROUP BY service, name, kind ORDER BY COUNT(*) DESC, service, name")
            .map_err(|e| SliError::Graph(e.to_string()))?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .map_err(|e| SliError::Graph(e.to_string()))?;
        rows.filter_map(Result::ok)
            .filter(|(s, _, _, _)| services.contains(s))
            .take(MAX_SPANS)
            .map(|(s, n, k, c)| format!("- {s} | {n} | {k} | {c} spans"))
            .collect()
    };

    let menu: Vec<String> = menu_for(kind).iter().map(|t| tenet_word(*t)).collect();
    let mut body = format!(
        "journey: {} (kind {}, entry point {})\nmenu of tenets for this kind: {}\n",
        journey["name"].as_str().unwrap_or(""),
        kind_word(kind),
        entry,
        menu.join(", ")
    );
    body.push_str("top failure modes (id | component | name | tenet | scores | priority):\n");
    for t in tops.iter().take(MAX_LISTED) {
        body.push_str(&t.line);
        body.push('\n');
    }
    body.push_str("components you may measure at (id | name | kind | service):\n");
    for (_, line) in components.values().take(MAX_LISTED) {
        body.push_str(line);
        body.push('\n');
    }
    body.push_str("spans in the store (service | name | kind | count):\n");
    for l in &inventory {
        body.push_str(l);
        body.push('\n');
    }
    let preamble = "You are an SRE assistant proposing service level indicators for ONE journey from the data \
         below. Propose one or two boundary SLIs first, then at most three component SLIs. Use only tenets from \
         the menu, only component ids from the component list for `measured_at`, and only failure mode ids from \
         the failure mode list. An SLI is a ratio of good events to valid events, never a percentile.";
    let inputs = [("journey_and_inventory", body.as_str())];
    let ctx = build_context(&ContextRequest {
        graph: graph.as_ref(),
        journey: cfg.journey,
        stage: Stage::Sli,
        preamble,
        inputs: &inputs,
        budget_tokens: cfg.budget_tokens,
        redactor: cfg.redactor,
    })
    .map_err(SliError::Context)?;
    let answer = match run_structured(
        cfg.provider,
        cfg.redactor,
        Stage::Sli,
        ChatRequest::new(cfg.model, ctx.system, ctx.user),
        &schema,
        cfg.tally,
    ) {
        Ok(a) => a,
        Err(StructuredError::Provider {
            error: ProviderError::CostCap { .. },
            ..
        }) => return Err(SliError::CostCap),
        Err(e) => return Err(SliError::InvalidOutput(e.reason())),
    };

    let mut report = SliReport::default();
    let mut kept: Vec<(SliScope, Sli, Id, Vec<Id>)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for p in answer.value["slis"].as_array().cloned().unwrap_or_default() {
        let name = text(p["name"].as_str().unwrap_or(""), cfg.redactor);
        let reject = |report: &mut SliReport, why: String| {
            report.rejected.push(Rejected {
                sli: name.clone(),
                reason: why,
            });
        };
        let scope = if p["scope"].as_str() == Some("boundary") {
            SliScope::Boundary
        } else {
            SliScope::Component
        };
        let Ok(tenet) = serde_json::from_value::<Tenet>(p["tenet"].clone()) else {
            reject(&mut report, "its tenet is not one of the eight".into());
            continue;
        };
        let at = p["measured_at"].as_str().unwrap_or("");
        if !components.contains_key(at) {
            reject(
                &mut report,
                format!(
                    "`{at}` is not a component in the graph: an SLI is measured at a component you were given"
                ),
            );
            continue;
        }
        let mut links: Vec<&Top> = Vec::new();
        let mut bad_link: Option<String> = None;
        for fm in p["failure_modes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            match tops.iter().find(|t| t.id.as_str() == fm) {
                Some(t) => links.push(t),
                None => bad_link = Some(fm.to_owned()),
            }
        }
        if let Some(b) = bad_link {
            reject(
                &mut report,
                format!(
                    "`{b}` is not one of the top failure modes you were given (verified or approved, High or Critical)"
                ),
            );
            continue;
        }
        if links.is_empty() {
            reject(&mut report, "it links no failure mode".into());
            continue;
        }
        let valid: Result<ValidEvents, _> = serde_json::from_value(p["valid"].clone());
        let good: Result<GoodEvents, _> = serde_json::from_value(p["good"].clone());
        let threshold: Result<Option<Threshold>, _> =
            serde_json::from_value(p["threshold"].clone());
        let (Ok(mut valid), Ok(mut good), Ok(threshold)) = (valid, good, threshold) else {
            reject(
                &mut report,
                "its valid or good events could not be read".into(),
            );
            continue;
        };
        valid.description = text(&valid.description, cfg.redactor);
        valid.service = text(&valid.service, cfg.redactor);
        valid.name = text(&valid.name, cfg.redactor);
        good.description = text(&good.description, cfg.redactor);
        let evidence = links[0].evidence_ref.clone();
        let Some(envelope) = Confidence::new(0.6).ok().and_then(|c| {
            Some(
                FactEnvelope::new(
                    Source::Llm,
                    c,
                    EvidenceRef::new(&evidence).ok()?,
                    Stage::Sli,
                    Timestamp(cfg.now),
                )
                .with_commit(cfg.commit),
            )
        }) else {
            reject(&mut report, "its evidence id is not usable".into());
            continue;
        };
        let slug = format!(
            "{}.{}.{}",
            if scope == SliScope::Boundary {
                "boundary"
            } else {
                "component"
            },
            safe(at.trim_start_matches("component:")),
            tenet_word(tenet)
        );
        let Ok(sli_id) = Id::new(format!("sli:{slug}")) else {
            reject(&mut report, "its id could not be formed".into());
            continue;
        };
        let sli = Sli {
            id: sli_id.clone(),
            name: name.clone(),
            tenet,
            scope,
            valid,
            good,
            threshold,
            envelope,
        };
        if let Err(e) = validate_proposal(kind, &sli) {
            reject(&mut report, e.to_string());
            continue;
        }
        if let Err(e) = validate_ratio(&sli) {
            reject(&mut report, e.to_string());
            continue;
        }
        if name.is_empty() || !seen.insert(sli_id.as_str().to_owned()) {
            reject(
                &mut report,
                "it has no name, or the same tenet is already measured at that component".into(),
            );
            continue;
        }
        let Ok(at_id) = Id::new(at) else {
            reject(&mut report, "its component id is not usable".into());
            continue;
        };
        kept.push((
            scope,
            sli,
            at_id,
            links.iter().map(|t| t.id.clone()).collect(),
        ));
    }

    // R9: at most two boundary SLIs and three component SLIs, boundary first.
    let mut ordered: Vec<(SliScope, Sli, Id, Vec<Id>)> = Vec::new();
    for want in [SliScope::Boundary, SliScope::Component] {
        let cap = if want == SliScope::Boundary {
            MAX_BOUNDARY
        } else {
            MAX_COMPONENT
        };
        let word = if want == SliScope::Boundary {
            "boundary"
        } else {
            "component"
        };
        let mut n = 0;
        for item in kept.iter().filter(|k| k.0 == want) {
            if n < cap {
                n += 1;
                ordered.push(item.clone());
            } else {
                report.rejected.push(Rejected {
                    sli: item.1.name.clone(),
                    reason: format!(
                        "a journey has at most {cap} {word} SLIs (R9); this one is over the limit"
                    ),
                });
            }
        }
        if want == SliScope::Boundary {
            report.boundary = n;
        } else {
            report.component = n;
        }
    }
    if report.boundary == 0 {
        return Err(SliError::NoBoundary);
    }

    let mut nodes: Vec<NodeRecord> = Vec::new();
    let mut edges: Vec<EdgeRecord> = Vec::new();
    for (_, sli, at, links) in ordered {
        let env = |e: &FactEnvelope| e.clone();
        let encode = |e: String| SliError::Graph(e);
        nodes.push(
            NodeRecord::new(NodeKind::Sli, &sli.id, &sli).map_err(|e| encode(e.to_string()))?,
        );
        edges.push(
            EdgeRecord::new(
                EdgeKind::MeasuredAt,
                &sli.id,
                &at,
                &MeasuredAt {
                    from: sli.id.clone(),
                    to: at.clone(),
                    envelope: env(&sli.envelope),
                },
            )
            .map_err(|e| encode(e.to_string()))?,
        );
        for fm in links {
            edges.push(
                EdgeRecord::new(
                    EdgeKind::Detects,
                    &sli.id,
                    &fm,
                    &Detects {
                        from: sli.id.clone(),
                        to: fm.clone(),
                        envelope: env(&sli.envelope),
                    },
                )
                .map_err(|e| encode(e.to_string()))?,
            );
        }
    }
    Ok((Batch { nodes, edges }, report))
}

/// Run the SLI stage: it may start once the FMEA is approved (R4); the model's proposals are
/// written, the validator checks what they cite, and the stage awaits approval.
pub fn run_sli_stage(cfg: &SliRun<'_>) -> Result<SliReport, SliError> {
    let engine = cfg.engine;
    engine.ensure_can_start(cfg.run_id, Stage::Sli)?;
    engine.start(cfg.run_id, Stage::Sli, cfg.now)?;
    let step = || -> Result<SliReport, SliError> {
        let (batch, mut report) = propose(cfg)?;
        engine.append(cfg.run_id, Stage::Sli, &batch, cfg.now)?;
        let results = engine.validate_stage(cfg.run_id, Stage::Sli, cfg.code, cfg.now)?;
        report.unverified = results
            .into_iter()
            .filter_map(|r| match r.verdict {
                Verdict::Unverified { reason } => Some((r.fact.to_string(), reason)),
                _ => None,
            })
            .collect();
        engine.complete(cfg.run_id, Stage::Sli, &Batch::default(), cfg.now)?;
        Ok(report)
    };
    match step() {
        Ok(r) => Ok(r),
        Err(e) => {
            let reason = match &e {
                SliError::CostCap => "cost_cap".to_owned(),
                other => format!("sli_failed: {other}"),
            };
            let running = engine
                .status(cfg.run_id, Stage::Sli)
                .is_ok_and(|s| s.status == StageStatus::Running);
            if !running {
                return Err(e);
            }
            match engine.fail(cfg.run_id, Stage::Sli, &reason, cfg.now) {
                Ok(()) => Err(e),
                Err(f) => Err(SliError::Stage(f)),
            }
        }
    }
}
