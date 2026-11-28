//! Skill files (S2.7): one Markdown file per LLM stage in `skills/`, embedded in the binary.
//!
//! Each file states the method, the output schema (the first `json` block under `## Output
//! schema`) and worked examples (every `json` block under `## Worked examples`). The loader
//! attaches exactly one skill to a stage prompt (R10): [`attach`] fails if the finished text
//! carries a second skill marker.

use std::fmt;

use llm::provider::OutputSchema;
use serde_json::Value;
use sre_core::Stage;

/// Every skill file starts with `<!-- skill:NAME -->`.
const MARKER_PREFIX: &str = "<!-- skill:";

const FILES: [(Stage, &str, &str); 6] = [
    (
        Stage::Journey,
        "journey",
        include_str!("../../../skills/journey.md"),
    ),
    (
        Stage::Topology,
        "topology",
        include_str!("../../../skills/topology.md"),
    ),
    (Stage::Code, "code", include_str!("../../../skills/code.md")),
    (Stage::Fmea, "fmea", include_str!("../../../skills/fmea.md")),
    (Stage::Sli, "sli", include_str!("../../../skills/sli.md")),
    (Stage::Slo, "slo", include_str!("../../../skills/slo.md")),
];

#[derive(Debug, Clone, PartialEq)]
pub enum SkillError {
    /// The stage has no skill (it is deterministic).
    NoSkillForStage(Stage),
    /// The text carries no skill marker.
    NoSkill,
    /// The text carries more than one skill (R10).
    MoreThanOne { found: usize },
    /// The skill file is malformed.
    Malformed { skill: &'static str, reason: String },
}

impl fmt::Display for SkillError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSkillForStage(s) => write!(f, "stage {s:?} has no skill file"),
            Self::NoSkill => f.write_str("the prompt carries no skill"),
            Self::MoreThanOne { found } => {
                write!(
                    f,
                    "the prompt carries {found} skills; exactly one is allowed (R10)"
                )
            }
            Self::Malformed { skill, reason } => {
                write!(f, "skill `{skill}` is malformed: {reason}")
            }
        }
    }
}

impl std::error::Error for SkillError {}

#[derive(Debug, Clone)]
pub struct Skill {
    pub stage: Stage,
    pub name: &'static str,
    /// The whole file.
    pub text: &'static str,
    schema: Value,
    examples: Vec<Value>,
}

impl Skill {
    /// The JSON Schema the stage's answer must satisfy.
    pub fn schema(&self) -> &Value {
        &self.schema
    }

    pub fn examples(&self) -> &[Value] {
        &self.examples
    }

    /// The schema as a request's structured-output schema (S2.5).
    pub fn output_schema(&self) -> OutputSchema {
        OutputSchema::new(self.name, self.schema.clone())
    }
}

/// The text of `## heading`, up to the next `## ` heading.
fn section<'a>(text: &'a str, heading: &str) -> Option<&'a str> {
    let start = text.find(&format!("\n{heading}\n"))? + heading.len() + 2;
    let rest = &text[start..];
    Some(rest.find("\n## ").map_or(rest, |end| &rest[..end]))
}

/// Every fenced ```json block in `text`.
fn json_blocks(text: &str) -> Vec<&str> {
    let mut blocks = vec![];
    let mut rest = text;
    while let Some(open) = rest.find("```json\n") {
        let after = &rest[open + 8..];
        let Some(close) = after.find("\n```") else {
            break;
        };
        blocks.push(&after[..close]);
        rest = &after[close + 4..];
    }
    blocks
}

fn parse(stage: Stage, name: &'static str, text: &'static str) -> Result<Skill, SkillError> {
    let bad = |reason: String| SkillError::Malformed {
        skill: name,
        reason,
    };
    let schema_text = section(text, "## Output schema")
        .and_then(|s| json_blocks(s).into_iter().next())
        .ok_or_else(|| bad("no json block under `## Output schema`".into()))?;
    let schema: Value =
        serde_json::from_str(schema_text).map_err(|e| bad(format!("schema is not JSON: {e}")))?;
    let examples = section(text, "## Worked examples")
        .map(json_blocks)
        .unwrap_or_default()
        .into_iter()
        .map(|b| serde_json::from_str(b).map_err(|e| bad(format!("an example is not JSON: {e}"))))
        .collect::<Result<Vec<Value>, _>>()?;
    Ok(Skill {
        stage,
        name,
        text,
        schema,
        examples,
    })
}

/// The skill for `stage`, or `None` for stages that are deterministic (service view, baseline,
/// dashboard).
pub fn skill_for(stage: Stage) -> Result<Option<Skill>, SkillError> {
    FILES
        .iter()
        .find(|(s, _, _)| *s == stage)
        .map(|(s, name, text)| parse(*s, name, text))
        .transpose()
}

/// Fail unless `text` carries exactly one skill marker.
pub fn check_single(text: &str) -> Result<(), SkillError> {
    match text.matches(MARKER_PREFIX).count() {
        0 => Err(SkillError::NoSkill),
        1 => Ok(()),
        found => Err(SkillError::MoreThanOne { found }),
    }
}

/// `preamble` followed by the stage's skill, checked to carry exactly one skill.
pub fn attach(stage: Stage, preamble: &str) -> Result<String, SkillError> {
    let skill = skill_for(stage)?.ok_or(SkillError::NoSkillForStage(stage))?;
    let prompt = format!("{preamble}\n\n{}", skill.text);
    check_single(&prompt)?;
    Ok(prompt)
}
