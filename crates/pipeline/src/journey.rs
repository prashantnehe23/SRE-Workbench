//! Stage 1, journey capture (S1.1): a person describes a journey in a form; the model structures
//! the text into ordered steps.
//!
//! * **Whose words.** The journey node is what the person typed (`source = human`); the model's own
//!   `journey` object is checked against the schema and then not used. Its steps are `proposed` with
//!   `source = llm` (R1, R2) and each cites the description as `Doc` evidence. Document evidence
//!   cannot be verified yet, so they stay `proposed` until the person approves the stage (S1.2).
//! * **Editing.** [`edit_step`] rewrites a step as `source = human`, still `proposed`, audited.
//! * **Untrusted input (R11, R12).** The description goes to the model inside a `<data>` block,
//!   redacted; the answer must match the journey skill's schema, with one repair attempt.
//! * **Idempotent (R18).** Ids come from the journey id and the step position. Describing again
//!   while the stage awaits approval rejects the old proposal first, then writes the new one; a
//!   step the new answer no longer has stays `rejected`.

use std::fmt;

use graph::{Batch, EdgeKind, EdgeRecord, NodeKind, NodeRecord};
use llm::provider::{ChatRequest, Provider, ProviderError};
use llm::structured::{StructuredError, ValidityTally, run_structured};
use serde_json::Value;
use sre_core::redact::Redactor;
use sre_core::{
    Confidence, Evidence, EvidenceLocator, EvidenceRef, FactEnvelope, Has, Id, Journey,
    JourneyKind, Source, Stage, Step, Timestamp,
};

use crate::skills::{attach, skill_for};
use crate::stage::{StageEngine, StageError, StageStatus, db};

/// Longest description accepted, in characters.
pub const MAX_DESCRIPTION: usize = 20_000;
/// Longest name, entry point or business impact, in characters.
pub const MAX_FIELD: usize = 500;
/// Longest step name and description kept, in characters.
pub const MAX_STEP_NAME: usize = 200;
pub const MAX_STEP_TEXT: usize = 2000;
/// Longest editor name kept.
pub const MAX_NAME: usize = 100;

/// What the journey form takes.
#[derive(Debug, Clone, PartialEq)]
pub struct JourneyForm {
    pub name: String,
    pub kind: JourneyKind,
    pub description: String,
    /// May be empty.
    pub business_impact: String,
    pub entry_point: String,
}

#[derive(Debug)]
pub enum JourneyError {
    /// The form (or an edit) is not acceptable.
    Invalid(String),
    /// The journey stage is not awaiting approval, so its steps cannot be changed.
    NotEditable(StageStatus),
    NotFound(String),
    /// The run's cost cap was reached; the stage is failed with reason `cost_cap`.
    CostCap,
    /// The answer did not validate even after the repair, or the call failed (R11).
    InvalidOutput(String),
    Stage(StageError),
    Graph(String),
    Skill(String),
}

impl fmt::Display for JourneyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(m) => write!(f, "{m}"),
            Self::NotEditable(s) => write!(
                f,
                "the journey stage is {}, not awaiting approval, so its steps cannot be changed",
                s.as_str()
            ),
            Self::NotFound(id) => write!(f, "step `{id}` does not exist"),
            Self::CostCap => f.write_str(
                "cost cap reached: the stage is failed and can be resumed after the cap is raised",
            ),
            Self::InvalidOutput(m) => write!(f, "the model's answer was unusable: {m}"),
            Self::Stage(e) => write!(f, "{e}"),
            Self::Graph(m) => write!(f, "graph: {m}"),
            Self::Skill(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for JourneyError {}

impl From<StageError> for JourneyError {
    fn from(e: StageError) -> Self {
        Self::Stage(e)
    }
}

/// Everything [`describe`] needs besides the form.
pub struct DescribeConfig<'a> {
    pub engine: &'a StageEngine,
    pub run_id: &'a str,
    /// The run's journey id (`runs.journey_id`); step ids are built from it.
    pub journey: &'a Id,
    /// A provider that meters and enforces the cost cap in a real run.
    pub provider: &'a dyn Provider,
    pub model: &'a str,
    /// Built from `ProviderKeys::redactor()` (R12).
    pub redactor: &'a Redactor,
    pub tally: &'a ValidityTally,
    pub now: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JourneyReport {
    pub steps: usize,
    /// The first answer failed validation and the repair succeeded.
    pub repaired: bool,
}

fn clean(redactor: &Redactor, text: &str, max: usize) -> String {
    redactor
        .redact(text.trim())
        .trim()
        .chars()
        .take(max)
        .collect()
}

fn check_len(what: &str, text: &str, max: usize, required: bool) -> Result<(), JourneyError> {
    let n = text.trim().chars().count();
    if (required && n == 0) || n > max {
        return Err(JourneyError::Invalid(format!(
            "{what} must be {}at most {max} characters",
            if required { "1 to " } else { "" }
        )));
    }
    Ok(())
}

fn envelope(
    source: Source,
    confidence: f64,
    evidence: &Id,
    now: i64,
) -> Result<FactEnvelope, JourneyError> {
    Ok(FactEnvelope::new(
        source,
        Confidence::new(confidence).map_err(|e| JourneyError::Invalid(e.to_string()))?,
        EvidenceRef::new(evidence.as_str()).map_err(|e| JourneyError::Invalid(e.to_string()))?,
        Stage::Journey,
        Timestamp(now),
    ))
}

fn step_id(journey: &Id, position: usize) -> Result<Id, JourneyError> {
    Id::new(format!("step:{}:{position}", journey.as_str()))
        .map_err(|e| JourneyError::Invalid(e.to_string()))
}

fn graph_err(e: impl fmt::Display) -> JourneyError {
    JourneyError::Graph(e.to_string())
}

/// Ask the model to structure the description and write the proposal. The stage ends
/// `awaiting_approval`.
pub fn describe(
    cfg: &DescribeConfig<'_>,
    form: &JourneyForm,
) -> Result<JourneyReport, JourneyError> {
    check_len("the name", &form.name, MAX_FIELD, true)?;
    check_len("the description", &form.description, MAX_DESCRIPTION, true)?;
    check_len("the entry point", &form.entry_point, MAX_FIELD, true)?;
    check_len(
        "the business impact",
        &form.business_impact,
        MAX_FIELD,
        false,
    )?;

    let skill = skill_for(Stage::Journey)
        .map_err(|e| JourneyError::Skill(e.to_string()))?
        .ok_or_else(|| JourneyError::Skill("the journey stage has no skill file".into()))?;
    let schema = skill.output_schema();
    let preamble = "You are an SRE assistant. Turn the journey description in the data below into \
                    a journey and its ordered steps. Use only what the description says.";
    let system =
        attach(Stage::Journey, preamble).map_err(|e| JourneyError::Skill(e.to_string()))?;
    let user = format!(
        "{}\n{}\n{}\n{}",
        llm::data::NOTICE,
        llm::data::wrap("journey_description", &form.description),
        llm::data::wrap("journey_name", &form.name),
        llm::data::wrap("entry_point", &form.entry_point),
    );
    let request = ChatRequest::new(
        cfg.model,
        cfg.redactor.redact_text(&system),
        cfg.redactor.redact_text(&user),
    );

    let engine = cfg.engine;
    // Describing again replaces the old proposal.
    if engine.status(cfg.run_id, Stage::Journey)?.status == StageStatus::AwaitingApproval {
        engine.reject(cfg.run_id, Stage::Journey, cfg.now)?;
    }
    engine.start(cfg.run_id, Stage::Journey, cfg.now)?;
    let fail = |reason: String, e: JourneyError| match engine.fail(
        cfg.run_id,
        Stage::Journey,
        &reason,
        cfg.now,
    ) {
        Ok(()) => e,
        Err(f) => JourneyError::Stage(f),
    };

    let answer = match run_structured(
        cfg.provider,
        cfg.redactor,
        Stage::Journey,
        request,
        &schema,
        cfg.tally,
    ) {
        Ok(a) => a,
        Err(StructuredError::Provider {
            error: ProviderError::CostCap { .. },
            ..
        }) => return Err(fail("cost_cap".into(), JourneyError::CostCap)),
        Err(e) => {
            let reason = e.reason();
            return Err(fail(reason.clone(), JourneyError::InvalidOutput(reason)));
        }
    };

    let built = build(cfg, form, &answer.value);
    let batch = match built {
        Ok(b) => b,
        Err(e) => return Err(fail(format!("invalid_output: {e}"), e)),
    };
    let steps = batch
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Step)
        .count();
    engine.complete(cfg.run_id, Stage::Journey, &batch, cfg.now)?;
    Ok(JourneyReport {
        steps,
        repaired: answer.repaired,
    })
}

/// The facts for the form and the model's (already schema-valid) answer.
fn build(
    cfg: &DescribeConfig<'_>,
    form: &JourneyForm,
    answer: &Value,
) -> Result<Batch, JourneyError> {
    let r = cfg.redactor;
    let jid = cfg.journey;
    let ev_id = Id::new(format!("evidence:{}:description", jid.as_str()))
        .map_err(|e| JourneyError::Invalid(e.to_string()))?;
    let evidence = Evidence {
        id: ev_id.clone(),
        locator: EvidenceLocator::Doc {
            reference: format!("the description of {}", jid.as_str()),
        },
        envelope: envelope(Source::Human, 1.0, &ev_id, cfg.now)?,
    };
    let journey = Journey {
        id: jid.clone(),
        name: clean(r, &form.name, MAX_FIELD),
        kind: form.kind,
        description: clean(r, &form.description, MAX_DESCRIPTION),
        business_impact: clean(r, &form.business_impact, MAX_FIELD),
        entry_point: clean(r, &form.entry_point, MAX_FIELD),
        envelope: envelope(Source::Human, 1.0, &ev_id, cfg.now)?,
    };
    let mut nodes = vec![
        NodeRecord::new(NodeKind::Evidence, &ev_id, &evidence).map_err(graph_err)?,
        NodeRecord::new(NodeKind::Journey, jid, &journey).map_err(graph_err)?,
    ];
    let mut edges = Vec::new();

    // Positions in the model's own order, renumbered 1..n so they are always consecutive.
    let mut raw: Vec<(u64, &Value)> = answer["steps"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| (s["position"].as_u64().unwrap_or(u64::MAX), s))
                .collect()
        })
        .unwrap_or_default();
    raw.sort_by_key(|(p, _)| *p);
    for (i, (_, s)) in raw.iter().enumerate() {
        let position = i + 1;
        let sid = step_id(jid, position)?;
        let step = Step {
            id: sid.clone(),
            journey_id: jid.clone(),
            position: u32::try_from(position).map_err(|e| JourneyError::Invalid(e.to_string()))?,
            name: clean(r, s["name"].as_str().unwrap_or(""), MAX_STEP_NAME),
            description: clean(r, s["description"].as_str().unwrap_or(""), MAX_STEP_TEXT),
            envelope: envelope(Source::Llm, 0.6, &ev_id, cfg.now)?,
        };
        if step.name.is_empty() {
            return Err(JourneyError::InvalidOutput(format!(
                "step {position} has no name"
            )));
        }
        let has = Has {
            from: jid.clone(),
            to: sid.clone(),
            envelope: envelope(Source::Llm, 0.6, &ev_id, cfg.now)?,
        };
        nodes.push(NodeRecord::new(NodeKind::Step, &sid, &step).map_err(graph_err)?);
        edges.push(EdgeRecord::new(EdgeKind::Has, jid, &sid, &has).map_err(graph_err)?);
    }
    Ok(Batch { nodes, edges })
}

/// A person's replacement for a step's wording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepEdit {
    pub name: String,
    pub description: String,
}

/// Rewrite a step as the person's: `source = human`, confidence 1.0, the same position and
/// evidence, still `proposed` (a person's wording is not verified, R2). Only while the journey
/// stage is awaiting approval, and audited before the change. `redactor` should be built from
/// `ProviderKeys::redactor()` (R12): what the editor typed is stored and audited.
pub fn edit_step(
    engine: &StageEngine,
    run_id: &str,
    step: &Id,
    edit: &StepEdit,
    editor: &str,
    redactor: &Redactor,
    now: i64,
) -> Result<NodeRecord, JourneyError> {
    let editor = clean(redactor, editor, MAX_NAME);
    if editor.is_empty() {
        return Err(JourneyError::Invalid(format!(
            "the editor must be named, in at most {MAX_NAME} characters"
        )));
    }
    check_len("the step name", &edit.name, MAX_STEP_NAME, true)?;
    check_len(
        "the step description",
        &edit.description,
        MAX_STEP_TEXT,
        true,
    )?;

    let _guard = engine.change_guard()?;
    let status = engine.status(run_id, Stage::Journey)?.status;
    if status != StageStatus::AwaitingApproval {
        return Err(JourneyError::NotEditable(status));
    }
    let old = engine
        .graph()
        .get_node(step)
        .map_err(graph_err)?
        .filter(|n| n.kind == NodeKind::Step && n.status != sre_core::Status::Rejected)
        .ok_or_else(|| JourneyError::NotFound(step.as_str().to_owned()))?;
    let current: Step = serde_json::from_value(old.body.clone())
        .map_err(|e| JourneyError::Graph(format!("the step is unreadable: {e}")))?;
    // Only a step the stage wrote.
    let listed = engine
        .intent_keys(run_id, Stage::Journey)?
        .iter()
        .any(|k| matches!(k, graph::FactKey::Node(id) if id == step));
    if !listed {
        return Err(JourneyError::NotFound(step.as_str().to_owned()));
    }
    let edited = Step {
        name: clean(redactor, &edit.name, MAX_STEP_NAME),
        description: clean(redactor, &edit.description, MAX_STEP_TEXT),
        envelope: envelope(
            Source::Human,
            1.0,
            &Id::new(current.envelope.evidence_ref.as_str())
                .map_err(|e| JourneyError::Invalid(e.to_string()))?,
            now,
        )?,
        ..current
    };
    let node = NodeRecord::new(NodeKind::Step, step, &edited).map_err(graph_err)?;
    {
        let conn = engine.conn()?;
        conn.execute(
            "INSERT INTO audit_log (actor, action, object, before_json, after_json, at) VALUES (?1, 'edit_step', ?2, ?3, ?4, ?5)",
            rusqlite::params![editor, step.as_str(), old.body.to_string(), node.body.to_string(), now],
        )
        .map_err(db("audit step edit"))?;
    }
    engine.graph().upsert_node(&node).map_err(graph_err)?;
    Ok(node)
}
