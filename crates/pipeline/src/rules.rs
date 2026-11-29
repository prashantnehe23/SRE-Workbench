//! A person edits or rejects a rule (S4.4).
//!
//! * An edit writes the rule again with `source = human` (R1), the person's wording and a status of
//!   `proposed`. It then goes through the validator like any other fact (R2): the rule keeps the
//!   evidence it cited, so if the cited code still holds it becomes `verified`; if there is no code to
//!   check against, or it does not hold, it stays `proposed` and the caller is told why.
//! * A rejection takes the rule, its edge and its own evidence out of the stage (`withdraw`), so the
//!   stage can still be approved without it.
//!
//! Both only work while the code stage is awaiting approval, are audited (who, what, before, after),
//! and never touch `approved` output: once a stage is approved its facts are the record.

use std::fmt;

use graph::{EdgeKey, EdgeKind, FactKey, NodeKind, NodeRecord};
use serde_json::Value;
use sre_core::redact::Redactor;
use sre_core::{
    Confidence, EvidenceRef, FactEnvelope, Id, Rule, RuleKind, Source, Stage, Status, Timestamp,
};

use crate::stage::{StageEngine, StageError, StageStatus, db};
use crate::validator::{CodeSource, Validator, ValidatorError, Verdict};

/// Longest statement accepted, in characters.
pub const MAX_STATEMENT: usize = 2000;
/// Longest editor name and rejection reason kept, in characters.
pub const MAX_NAME: usize = 100;
pub const MAX_REASON: usize = 500;

#[derive(Debug)]
pub enum RuleEditError {
    /// No such rule (or it was rejected already).
    NotFound(String),
    /// The statement or editor is not acceptable.
    Invalid(String),
    /// The code stage is not awaiting approval, so its facts cannot be changed.
    NotEditable(StageStatus),
    Stage(StageError),
    Graph(String),
    Validator(ValidatorError),
}

impl fmt::Display for RuleEditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "rule `{id}` does not exist"),
            Self::Invalid(m) => write!(f, "{m}"),
            Self::NotEditable(s) => write!(
                f,
                "the code stage is {}, not awaiting approval, so its rules cannot be changed",
                s.as_str()
            ),
            Self::Stage(e) => write!(f, "{e}"),
            Self::Graph(m) => write!(f, "graph: {m}"),
            Self::Validator(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RuleEditError {}

impl From<StageError> for RuleEditError {
    fn from(e: StageError) -> Self {
        Self::Stage(e)
    }
}

/// What the person changed.
#[derive(Debug, Clone)]
pub struct RuleEdit {
    pub statement: String,
    pub kind: RuleKind,
}

/// The result of an edit.
#[derive(Debug, Clone, PartialEq)]
pub struct Edited {
    pub rule: NodeRecord,
    /// `None` if the validator verified it; otherwise why it is still `proposed`.
    pub unverified: Option<String>,
}

fn editable_rule(
    engine: &StageEngine,
    run_id: &str,
    rule_id: &Id,
) -> Result<(NodeRecord, Rule), RuleEditError> {
    let state = engine.status(run_id, Stage::Code)?;
    if state.status != StageStatus::AwaitingApproval {
        return Err(RuleEditError::NotEditable(state.status));
    }
    let node = engine
        .graph()
        .get_node(rule_id)
        .map_err(|e| RuleEditError::Graph(e.to_string()))?
        .filter(|n| n.kind == NodeKind::Rule && n.status != Status::Rejected)
        .ok_or_else(|| RuleEditError::NotFound(rule_id.as_str().to_owned()))?;
    let rule: Rule = serde_json::from_value(node.body.clone())
        .map_err(|e| RuleEditError::Graph(format!("the rule is unreadable: {e}")))?;
    Ok((node, rule))
}

fn audit(
    engine: &StageEngine,
    actor: &str,
    action: &str,
    object: &str,
    before: &Value,
    after: &Value,
    now: i64,
) -> Result<(), RuleEditError> {
    let conn = engine.conn()?;
    conn.execute(
        "INSERT INTO audit_log (actor, action, object, before_json, after_json, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![actor, action, object, before.to_string(), after.to_string(), now],
    )
    .map_err(db("audit rule change"))?;
    Ok(())
}

/// Text a person typed that is kept in the audit log: redacted (R12) and bounded.
fn clean(text: &str, max: usize) -> String {
    Redactor::standard()
        .redact(text.trim())
        .trim()
        .chars()
        .take(max)
        .collect()
}

fn check_editor(editor: &str) -> Result<String, RuleEditError> {
    if editor.trim().is_empty() || editor.trim().chars().count() > MAX_NAME {
        return Err(RuleEditError::Invalid(format!(
            "the editor must be named, in at most {MAX_NAME} characters"
        )));
    }
    Ok(clean(editor, MAX_NAME))
}

/// Replace a rule's wording and kind with a person's. `code` is where the cited lines are checked;
/// without it the rule stays `proposed`.
///
/// The change is audited before it is made, so none goes unrecorded; if a later step fails, a
/// `*_failed` entry says so and the error is returned.
pub fn edit_rule(
    engine: &StageEngine,
    run_id: &str,
    rule_id: &Id,
    edit: &RuleEdit,
    editor: &str,
    code: Option<&dyn CodeSource>,
    now: i64,
) -> Result<Edited, RuleEditError> {
    let editor = check_editor(editor)?;
    let statement = Redactor::standard()
        .redact(edit.statement.trim())
        .trim()
        .to_owned();
    if statement.is_empty() || statement.chars().count() > MAX_STATEMENT {
        return Err(RuleEditError::Invalid(format!(
            "the statement must be between 1 and {MAX_STATEMENT} characters"
        )));
    }
    // No approval or other change can come between the check below and the writes.
    let _guard = engine.change_guard()?;
    let (old, rule) = editable_rule(engine, run_id, rule_id)?;
    // Only a rule the stage wrote can be edited: an edit of any other would never be approved.
    let listed = engine
        .intent_keys(run_id, Stage::Code)?
        .iter()
        .any(|k| matches!(k, FactKey::Node(id) if *id == rule.id));
    if !listed {
        return Err(RuleEditError::NotFound(rule_id.as_str().to_owned()));
    }

    let mut envelope = FactEnvelope::new(
        Source::Human,
        Confidence::new(1.0).map_err(|e| RuleEditError::Invalid(e.to_string()))?,
        EvidenceRef::new(rule.envelope.evidence_ref.as_str())
            .map_err(|e| RuleEditError::Invalid(e.to_string()))?,
        Stage::Code,
        Timestamp(now),
    );
    if let Some(commit) = &rule.envelope.commit {
        envelope = envelope.with_commit(commit);
    }
    let edited = Rule {
        id: rule.id.clone(),
        component_id: rule.component_id.clone(),
        kind: edit.kind,
        statement,
        envelope,
    };
    let node = NodeRecord::new(NodeKind::Rule, &edited.id, &edited)
        .map_err(|e| RuleEditError::Graph(e.to_string()))?;
    audit(
        engine,
        &editor,
        "edit_rule",
        rule_id.as_str(),
        &old.body,
        &node.body,
        now,
    )?;
    let failed = |e: RuleEditError, what: &str| {
        let _ = audit(
            engine,
            &editor,
            what,
            rule_id.as_str(),
            &old.body,
            &serde_json::json!({"error": e.to_string()}),
            now,
        );
        e
    };
    // Written as `proposed`: only the validator makes it `verified` (R2).
    engine
        .graph()
        .upsert_node(&node)
        .map_err(|e| failed(RuleEditError::Graph(e.to_string()), "edit_rule_failed"))?;

    let key = FactKey::Node(edited.id.clone());
    let unverified = match code {
        None => Some(
            "no repository is registered for this project, so the cited code could not be checked"
                .to_owned(),
        ),
        Some(code) => {
            let v = Validator::new(engine.graph().as_ref(), code, engine);
            match v
                .validate(&key)
                .map_err(|e| failed(RuleEditError::Validator(e), "edit_rule_check_failed"))?
                .verdict
            {
                Verdict::Verified => None,
                Verdict::Unverified { reason } => Some(reason),
                Verdict::Skipped { status } => Some(format!("not checked: it is {status:?}")),
            }
        }
    };
    let stored = engine
        .graph()
        .get_node(&edited.id)
        .map_err(|e| RuleEditError::Graph(e.to_string()))?
        .ok_or_else(|| RuleEditError::NotFound(rule_id.as_str().to_owned()))?;
    Ok(Edited {
        rule: stored,
        unverified,
    })
}

/// Reject a rule: it, its edge from the component and its own evidence node are taken out of the
/// stage and marked `rejected`. Audited before it is done.
pub fn reject_rule(
    engine: &StageEngine,
    run_id: &str,
    rule_id: &Id,
    editor: &str,
    reason: Option<&str>,
    now: i64,
) -> Result<NodeRecord, RuleEditError> {
    let editor = check_editor(editor)?;
    let reason = reason
        .map(|r| clean(r, MAX_REASON))
        .filter(|r| !r.is_empty());
    let _guard = engine.change_guard()?;
    let (old, rule) = editable_rule(engine, run_id, rule_id)?;
    // The rule must be part of what the stage wrote; otherwise there is nothing to take out of it.
    let listed = engine
        .intent_keys(run_id, Stage::Code)?
        .iter()
        .any(|k| matches!(k, FactKey::Node(id) if *id == rule.id));
    if !listed {
        return Err(RuleEditError::NotFound(rule_id.as_str().to_owned()));
    }
    let mut keys = vec![
        FactKey::Node(rule.id.clone()),
        FactKey::Edge(EdgeKey::new(
            EdgeKind::Has,
            rule.component_id.clone(),
            rule.id.clone(),
        )),
    ];
    // The rule's own evidence goes with it; evidence shared with another fact stays.
    let own = format!("evidence:{}", rule.id.as_str());
    if rule.envelope.evidence_ref.as_str() == own
        && let Ok(id) = Id::new(own)
    {
        keys.push(FactKey::Node(id));
    }
    audit(
        engine,
        &editor,
        "reject_rule",
        rule_id.as_str(),
        &old.body,
        &serde_json::json!({"status": "rejected", "reason": reason}),
        now,
    )?;
    if let Err(e) = engine.withdraw(run_id, Stage::Code, &keys) {
        let e = RuleEditError::from(e);
        let _ = audit(
            engine,
            &editor,
            "reject_rule_failed",
            rule_id.as_str(),
            &old.body,
            &serde_json::json!({"error": e.to_string()}),
            now,
        );
        return Err(e);
    }
    let stored = engine
        .graph()
        .get_node(rule_id)
        .map_err(|e| RuleEditError::Graph(e.to_string()))?
        .filter(|n| n.status == Status::Rejected)
        .ok_or_else(|| RuleEditError::Graph("the rule was not rejected".into()))?;
    Ok(stored)
}
