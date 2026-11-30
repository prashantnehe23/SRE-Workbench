//! S13.2: the gates of the five design steps that have stages (the redesign's Ingest step has none).
//!
//! * **Steps and gates.** Journey (no number); Topology = topology, code, service view (gate 1);
//!   Failure modes = FMEA (gate 2); SLIs = SLI, baseline (gate 3); SLOs = SLO (gate 4).
//! * **Approving a step (R4).** The stages of a step run one after another, each only after the one
//!   before is approved, so approving a step approves the stages of it that are awaiting approval,
//!   one approval record per stage by the named person. The Topology step passes its gate through
//!   three approvals in turn (owner decision, 30 November 2026).
//! * **Blockers** are what stops approving now: the step before not passed, a stage that has not run,
//!   is running or failed, or a fact of a waiting stage that is still `proposed` **and that the
//!   workbench lets a person clear** (owner decision, 30 November 2026): a rule (edit or reject it)
//!   or an SLI (edit or drop it); failure modes join when S13.7 adds Verify and Reject. Other
//!   proposed facts (journey steps, which S1.2 approves with the stage, services, failure modes until
//!   S13.7) are `warnings`: shown on the card, approved as they stand if the person approves. Stages later in the step that have not run yet are not blockers;
//!   they are `remaining`.
//! * **Gates 3 and 4 are judged from records** (owner decision, same date): gate 3 passes when the
//!   SLI stage is approved and every approved SLI has a finished baseline; gate 4 when every approved
//!   SLI has an agreed SLO with a named approver. Neither has anything to click.

use std::collections::BTreeMap;
use std::fmt;

use graph::{FactKey, NodeKind, StoredFact};
use rusqlite::OptionalExtension;
use serde::Serialize;
use sre_core::{Stage, Status};

use crate::gate::{Decision, Gate, GateError, Verdict};
use crate::stage::{StageEngine, StageError, StageStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepId {
    Journey,
    Topology,
    Fmea,
    Sli,
    Slo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockerCode {
    PreviousGate,
    StageNotRun,
    StageRunning,
    StageFailed,
    ProposedFacts,
    /// A warning, not a blocker: proposed facts nothing on screen can clear yet.
    UncheckedFacts,
    NoApprovedSli,
    NoBaseline,
    NoSlo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Blocker {
    pub code: BlockerCode,
    /// One sentence a person can act on.
    pub message: String,
    pub count: Option<u64>,
    pub stage: Option<Stage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepGate {
    pub step: StepId,
    pub label: &'static str,
    pub gate: Option<u8>,
    pub stages: Vec<Stage>,
    /// Stages of the step awaiting approval now: what approving the step approves.
    pub awaiting: Vec<Stage>,
    /// Stages of the step that still have to run after the ones waiting now.
    pub remaining: Vec<Stage>,
    pub passed: bool,
    pub approvable: bool,
    pub blockers: Vec<Blocker>,
    /// Still-proposed facts that approving accepts as they stand: nothing on screen clears them yet.
    pub warnings: Vec<Blocker>,
}

/// The kinds of fact a person can clear on screen today (verify through the validator, edit, reject
/// or drop). A proposed fact of these kinds blocks its gate; any other is a warning.
const CLEARABLE: [NodeKind; 2] = [NodeKind::Rule, NodeKind::Sli];

struct StepDef {
    id: StepId,
    label: &'static str,
    gate: Option<u8>,
    stages: &'static [Stage],
    /// The stages a person approves through this step's gate.
    approved_here: &'static [Stage],
    /// How the previous step reads in "… must be approved first".
    as_previous: &'static str,
}

const STEPS: [StepDef; 5] = [
    StepDef {
        id: StepId::Journey,
        label: "Journey",
        gate: None,
        stages: &[Stage::Journey],
        approved_here: &[Stage::Journey],
        as_previous: "The journey must be approved first.",
    },
    StepDef {
        id: StepId::Topology,
        label: "Topology",
        gate: Some(1),
        stages: &[Stage::Topology, Stage::Code, Stage::ServiceView],
        approved_here: &[Stage::Topology, Stage::Code, Stage::ServiceView],
        as_previous: "Gate 1 (Topology) must be passed first.",
    },
    StepDef {
        id: StepId::Fmea,
        label: "Failure modes",
        gate: Some(2),
        stages: &[Stage::Fmea],
        approved_here: &[Stage::Fmea],
        as_previous: "Gate 2 (Failure modes) must be passed first.",
    },
    StepDef {
        id: StepId::Sli,
        label: "SLIs",
        gate: Some(3),
        stages: &[Stage::Sli, Stage::Baseline],
        approved_here: &[Stage::Sli],
        as_previous: "Gate 3 (SLIs) must be passed first.",
    },
    StepDef {
        id: StepId::Slo,
        label: "SLOs",
        gate: Some(4),
        stages: &[Stage::Slo],
        approved_here: &[],
        as_previous: "Gate 4 (SLOs) must be passed first.",
    },
];

#[derive(Debug)]
pub enum StepError {
    /// The step before is not passed.
    PreviousGate(String),
    /// Something blocks the gate; the message lists it.
    Blocked(String),
    /// No stage of the step is awaiting approval (or the gate is judged from records).
    NothingToApprove(String),
    Gate(GateError),
    Stage(StageError),
}

impl fmt::Display for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StepError::PreviousGate(m) | StepError::Blocked(m) | StepError::NothingToApprove(m) => {
                f.write_str(m)
            }
            StepError::Gate(e) => write!(f, "{e}"),
            StepError::Stage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for StepError {}

impl From<StageError> for StepError {
    fn from(e: StageError) -> Self {
        StepError::Stage(e)
    }
}

impl From<GateError> for StepError {
    fn from(e: GateError) -> Self {
        StepError::Gate(e)
    }
}

fn db(context: &str, e: impl fmt::Display) -> StepError {
    StepError::Stage(StageError::Db {
        context: context.into(),
        message: e.to_string(),
    })
}

/// "1 failure mode is", "2 failure modes are".
fn counted(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one} is")
    } else {
        format!("{n} {many} are")
    }
}

fn kind_words(kind: Option<NodeKind>) -> (&'static str, &'static str) {
    match kind {
        Some(NodeKind::Journey) => ("journey", "journeys"),
        Some(NodeKind::Step) => ("journey step", "journey steps"),
        Some(NodeKind::Service) => ("service", "services"),
        Some(NodeKind::Component) => ("component", "components"),
        Some(NodeKind::ExternalDependency) => ("external dependency", "external dependencies"),
        Some(NodeKind::FailureMode) => ("failure mode", "failure modes"),
        Some(NodeKind::Rule) => ("rule", "rules"),
        Some(NodeKind::Override) => ("override", "overrides"),
        Some(NodeKind::Sli) => ("SLI", "SLIs"),
        Some(NodeKind::Slo) => ("SLO", "SLOs"),
        Some(NodeKind::Evidence) => ("piece of evidence", "pieces of evidence"),
        None => ("link between facts", "links between facts"),
    }
}

/// The still-`proposed` facts a stage wrote, counted by kind.
fn proposed_in(
    engine: &StageEngine,
    run_id: &str,
    stage: Stage,
) -> Result<Vec<Blocker>, StepError> {
    let mut by_kind: BTreeMap<String, (u64, &'static str, &'static str, bool)> = BTreeMap::new();
    for key in engine.intent_keys(run_id, stage)? {
        let (status, kind) = match &key {
            FactKey::Node(id) => match engine
                .graph()
                .get_node(id)
                .map_err(|e| db("read a fact", e))?
            {
                Some(n) => (n.status, Some(n.kind)),
                None => continue,
            },
            FactKey::Edge(k) => match engine
                .graph()
                .get_edge(k)
                .map_err(|e| db("read a link", e))?
            {
                Some(e) => (e.status, None),
                None => continue,
            },
        };
        if status == Status::Proposed {
            let (one, many) = kind_words(kind);
            let clearable = kind.is_some_and(|k| CLEARABLE.contains(&k));
            by_kind
                .entry(many.to_owned())
                .or_insert((0, one, many, clearable))
                .0 += 1;
        }
    }
    Ok(by_kind
        .into_values()
        .map(|(n, one, many, clearable)| {
            let what = if n == 1 { "it" } else { "them" };
            let message = if clearable {
                format!(
                    "{} still proposed: edit or reject {what} first.",
                    counted(n, one, many)
                )
            } else {
                format!(
                    "{} proposed and not checked; approving accepts {what} as {}.",
                    counted(n, one, many),
                    if n == 1 { "it stands" } else { "they stand" }
                )
            };
            Blocker {
                code: if clearable {
                    BlockerCode::ProposedFacts
                } else {
                    BlockerCode::UncheckedFacts
                },
                message,
                count: Some(n),
                stage: Some(stage),
            }
        })
        .collect())
}

fn stage_blocker(stage: Stage, status: StageStatus, reason: Option<&str>) -> Option<Blocker> {
    let name = stage_words(stage);
    let (code, message) = match status {
        StageStatus::Pending => (
            BlockerCode::StageNotRun,
            format!("The {name} stage has not run yet."),
        ),
        StageStatus::Running => (
            BlockerCode::StageRunning,
            format!("The {name} stage is running."),
        ),
        StageStatus::Failed => (
            BlockerCode::StageFailed,
            match reason {
                Some(r) => format!("The {name} stage failed: {r}"),
                None => format!("The {name} stage failed."),
            },
        ),
        StageStatus::AwaitingApproval | StageStatus::Approved => return None,
    };
    Some(Blocker {
        code,
        message,
        count: None,
        stage: Some(stage),
    })
}

fn stage_words(stage: Stage) -> &'static str {
    match stage {
        Stage::Journey => "journey",
        Stage::Topology => "topology",
        Stage::Code => "code",
        Stage::ServiceView => "service view",
        Stage::Fmea => "FMEA",
        Stage::Sli => "SLI",
        Stage::Baseline => "baseline",
        Stage::Slo => "SLO",
        Stage::Dashboard => "dashboard",
    }
}

/// Approved SLIs, and how many of them lack a finished baseline and an agreed SLO.
fn sli_records(engine: &StageEngine, run_id: &str) -> Result<(u64, u64, u64), StepError> {
    let approved: Vec<String> = engine
        .graph()
        .list_by_status(Status::Approved)
        .map_err(|e| db("list approved facts", e))?
        .into_iter()
        .filter_map(|f| match f {
            StoredFact::Node(n) if n.kind == NodeKind::Sli => Some(n.id.as_str().to_owned()),
            _ => None,
        })
        .collect();
    let conn = engine.conn()?;
    let project: Option<String> = conn
        .query_row("SELECT project_id FROM runs WHERE id = ?1", [run_id], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|e| db("find the run's project", e))?;
    let project = project.unwrap_or_default();
    let (mut no_baseline, mut no_slo) = (0, 0);
    for sli in &approved {
        let done: bool = conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM simulations WHERE project_id = ?1 AND sli_id = ?2 AND status = 'done')",
                [&project, sli],
                |r| r.get(0),
            )
            .map_err(|e| db("look for a baseline", e))?;
        let agreed: bool = conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM slo_records s JOIN slo_approvals a ON a.project_id = s.project_id AND a.slo_id = s.slo_id \
                 WHERE s.project_id = ?1 AND s.sli_id = ?2 AND length(trim(a.name)) > 0)",
                [&project, sli],
                |r| r.get(0),
            )
            .map_err(|e| db("look for an agreed SLO", e))?;
        no_baseline += u64::from(!done);
        no_slo += u64::from(!agreed);
    }
    Ok((approved.len() as u64, no_baseline, no_slo))
}

/// What the gates are worked out from: each stage's state, a waiting stage's still-proposed facts,
/// and the approved SLIs' records (approved, without a baseline, without an agreed SLO).
trait Facts {
    fn state(&self, stage: Stage) -> Result<(StageStatus, Option<String>), StepError>;
    fn proposed(&self, stage: Stage) -> Result<Vec<Blocker>, StepError>;
    fn sli_records(&self) -> Result<(u64, u64, u64), StepError>;
}

struct RunFacts<'a> {
    engine: &'a StageEngine,
    run_id: &'a str,
}

impl Facts for RunFacts<'_> {
    fn state(&self, stage: Stage) -> Result<(StageStatus, Option<String>), StepError> {
        let s = self.engine.status(self.run_id, stage)?;
        Ok((s.status, s.failure_reason))
    }
    fn proposed(&self, stage: Stage) -> Result<Vec<Blocker>, StepError> {
        proposed_in(self.engine, self.run_id, stage)
    }
    fn sli_records(&self) -> Result<(u64, u64, u64), StepError> {
        sli_records(self.engine, self.run_id)
    }
}

/// A project that has not started a run: nothing has run, nothing is recorded.
struct NoRun;

impl Facts for NoRun {
    fn state(&self, _: Stage) -> Result<(StageStatus, Option<String>), StepError> {
        Ok((StageStatus::Pending, None))
    }
    fn proposed(&self, _: Stage) -> Result<Vec<Blocker>, StepError> {
        Ok(Vec::new())
    }
    fn sli_records(&self) -> Result<(u64, u64, u64), StepError> {
        Ok((0, 0, 0))
    }
}

/// The gates of a project that has not started a run yet.
pub fn step_gates_before_any_run() -> Vec<StepGate> {
    gates(&NoRun).unwrap_or_default()
}

/// The gate of every step that has stages, in order.
pub fn step_gates(engine: &StageEngine, run_id: &str) -> Result<Vec<StepGate>, StepError> {
    gates(&RunFacts { engine, run_id })
}

fn gates(facts: &dyn Facts) -> Result<Vec<StepGate>, StepError> {
    let mut out: Vec<StepGate> = Vec::new();
    let mut previous_passed = true;
    let mut previous_message = "";
    for def in &STEPS {
        let mut blockers = Vec::new();
        if !previous_passed {
            blockers.push(Blocker {
                code: BlockerCode::PreviousGate,
                message: previous_message.to_owned(),
                count: None,
                stage: None,
            });
        }
        let mut warnings = Vec::new();
        let mut awaiting = Vec::new();
        let mut remaining = Vec::new();
        let mut all_approved = true;
        let mut first_open = true;
        for &stage in def.approved_here {
            let (status_now, reason) = facts.state(stage)?;
            match status_now {
                StageStatus::Approved => {}
                StageStatus::AwaitingApproval => {
                    all_approved = false;
                    awaiting.push(stage);
                    for b in facts.proposed(stage)? {
                        if b.code == BlockerCode::UncheckedFacts {
                            warnings.push(b);
                        } else {
                            blockers.push(b);
                        }
                    }
                    first_open = false;
                }
                status => {
                    all_approved = false;
                    if status == StageStatus::Pending {
                        remaining.push(stage);
                    }
                    // Why nothing can be approved yet: the first stage that has not got that far.
                    if first_open && previous_passed {
                        blockers.extend(stage_blocker(stage, status, reason.as_deref()));
                    }
                    first_open = false;
                }
            }
        }
        // Gates 3 and 4 are judged from records once the SLI stage is approved.
        let mut passed = all_approved && !def.approved_here.is_empty();
        if matches!(def.id, StepId::Sli | StepId::Slo) && previous_passed && all_approved {
            let (approved, no_baseline, no_slo) = facts.sli_records()?;
            let missing = if def.id == StepId::Sli {
                no_baseline
            } else {
                no_slo
            };
            if approved == 0 {
                passed = false;
                blockers.push(Blocker {
                    code: BlockerCode::NoApprovedSli,
                    message: "No SLI is approved yet.".into(),
                    count: Some(0),
                    stage: Some(Stage::Sli),
                });
            } else if missing > 0 {
                passed = false;
                let lacks = if def.id == StepId::Sli {
                    "no finished baseline"
                } else {
                    "no agreed SLO"
                };
                let message = if missing == 1 {
                    format!("1 approved SLI has {lacks}.")
                } else {
                    format!("{missing} approved SLIs have {lacks}.")
                };
                let (code, stage) = if def.id == StepId::Sli {
                    (BlockerCode::NoBaseline, Stage::Baseline)
                } else {
                    (BlockerCode::NoSlo, Stage::Slo)
                };
                blockers.push(Blocker {
                    code,
                    message,
                    count: Some(missing),
                    stage: Some(stage),
                });
            } else {
                passed = true;
            }
        }
        let passed = passed && previous_passed;
        let approvable = !awaiting.is_empty() && blockers.is_empty();
        out.push(StepGate {
            step: def.id,
            label: def.label,
            gate: def.gate,
            stages: def.stages.to_vec(),
            awaiting,
            remaining,
            passed,
            approvable,
            blockers: if passed { Vec::new() } else { blockers },
            warnings: if passed { Vec::new() } else { warnings },
        });
        previous_passed = passed;
        previous_message = def.as_previous;
    }
    Ok(out)
}

/// Approve a step: one approval per stage of it that is awaiting approval, in order, by the named
/// person in `decision`. Refused, with nothing recorded, while the step before is not passed or any
/// blocker remains.
pub fn approve_step(
    gate: &Gate,
    run_id: &str,
    step: StepId,
    decision: &Decision,
    now: i64,
) -> Result<StepGate, StepError> {
    let engine = gate.engine();
    let gates = step_gates(engine, run_id)?;
    let here = gates
        .iter()
        .find(|g| g.step == step)
        .ok_or_else(|| StepError::NothingToApprove("unknown step".into()))?;
    if let Some(b) = here
        .blockers
        .iter()
        .find(|b| b.code == BlockerCode::PreviousGate)
    {
        return Err(StepError::PreviousGate(b.message.clone()));
    }
    if here.awaiting.is_empty() {
        let why = here
            .blockers
            .first()
            .map(|b| b.message.clone())
            .unwrap_or_else(|| "Nothing in this step is awaiting approval.".into());
        return Err(StepError::NothingToApprove(why));
    }
    if !here.blockers.is_empty() {
        let list: Vec<&str> = here.blockers.iter().map(|b| b.message.as_str()).collect();
        return Err(StepError::Blocked(list.join(" ")));
    }
    let approve = Decision {
        verdict: Verdict::Approve,
        ..decision.clone()
    };
    for &stage in &here.awaiting {
        gate.decide(run_id, stage, &approve, now)?;
    }
    step_gates(engine, run_id)?
        .into_iter()
        .find(|g| g.step == step)
        .ok_or_else(|| StepError::NothingToApprove("unknown step".into()))
}
