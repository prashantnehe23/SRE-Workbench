//! S2.7: one skill file per stage; the loader attaches exactly one to a prompt (R10).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use pipeline::skills::{SkillError, attach, check_single, skill_for};
use serde_json::Value;
use sre_core::Stage;

const WITH_SKILL: [(Stage, &str); 6] = [
    (Stage::Journey, "journey"),
    (Stage::Topology, "topology"),
    (Stage::Code, "code"),
    (Stage::Fmea, "fmea"),
    (Stage::Sli, "sli"),
    (Stage::Slo, "slo"),
];
const WITHOUT_SKILL: [Stage; 3] = [Stage::ServiceView, Stage::Baseline, Stage::Dashboard];

#[test]
fn the_skills_directory_holds_exactly_one_file_per_llm_stage() {
    let dir = format!("{}/../../skills", env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".md") && n != "README.md")
        .collect();
    files.sort();
    assert_eq!(
        files,
        [
            "code.md",
            "fmea.md",
            "journey.md",
            "sli.md",
            "slo.md",
            "topology.md"
        ]
    );
}

#[test]
fn every_llm_stage_has_a_skill_and_the_deterministic_ones_have_none() {
    for (stage, name) in WITH_SKILL {
        let skill = skill_for(stage)
            .unwrap()
            .unwrap_or_else(|| panic!("{name}"));
        assert_eq!(skill.name, name);
        assert!(
            skill.text.starts_with(&format!("<!-- skill:{name} -->")),
            "{name}"
        );
    }
    for stage in WITHOUT_SKILL {
        assert!(skill_for(stage).unwrap().is_none(), "{stage:?}");
    }
}

#[test]
fn each_skill_states_method_schema_and_worked_examples_and_references() {
    for (stage, name) in WITH_SKILL {
        let skill = skill_for(stage).unwrap().unwrap();
        for heading in [
            "## Method",
            "## Output schema",
            "## Worked examples",
            "## References",
        ] {
            assert!(skill.text.contains(heading), "{name} lacks {heading}");
        }
        assert!(!skill.examples().is_empty(), "{name} has no worked example");
        assert!(
            skill.text.split_whitespace().count() < 1500,
            "{name} is too long for the budget"
        );
    }
}

#[test]
fn every_worked_example_validates_against_its_own_schema() {
    for (stage, name) in WITH_SKILL {
        let skill = skill_for(stage).unwrap().unwrap();
        let validator =
            jsonschema::validator_for(skill.schema()).unwrap_or_else(|e| panic!("{name}: {e}"));
        for (i, example) in skill.examples().iter().enumerate() {
            let errors: Vec<String> = validator
                .iter_errors(example)
                .map(|e| e.to_string())
                .collect();
            assert!(errors.is_empty(), "{name} example {i}: {errors:?}");
        }
    }
}

/// Providers' strict structured output needs every object closed and every property required.
fn strict(schema: &Value, path: &str, problems: &mut Vec<String>) {
    match schema {
        Value::Object(map) => {
            if map.get("type").is_some_and(|t| t == "object") {
                if map.get("additionalProperties") != Some(&Value::Bool(false)) {
                    problems.push(format!("{path}: additionalProperties must be false"));
                }
                let props: Vec<&String> = map
                    .get("properties")
                    .and_then(Value::as_object)
                    .map(|p| p.keys().collect())
                    .unwrap_or_default();
                let required: Vec<&str> = map
                    .get("required")
                    .and_then(Value::as_array)
                    .map(|r| r.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                for p in props {
                    if !required.contains(&p.as_str()) {
                        problems.push(format!("{path}: property `{p}` is not required"));
                    }
                }
            }
            for (k, v) in map {
                strict(v, &format!("{path}/{k}"), problems);
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                strict(v, &format!("{path}/{i}"), problems);
            }
        }
        _ => {}
    }
}

#[test]
fn schemas_are_closed_with_every_property_required_so_strict_mode_accepts_them() {
    for (stage, name) in WITH_SKILL {
        let skill = skill_for(stage).unwrap().unwrap();
        let mut problems = vec![];
        strict(skill.schema(), name, &mut problems);
        assert!(problems.is_empty(), "{problems:?}");
    }
}

#[test]
fn a_stage_prompt_carries_exactly_one_skill() {
    for (stage, name) in WITH_SKILL {
        let prompt = attach(stage, "You are an SRE assistant.").unwrap();
        assert_eq!(prompt.matches("<!-- skill:").count(), 1, "{name}");
        assert!(prompt.contains(&format!("<!-- skill:{name} -->")));
        for (_, other) in WITH_SKILL.iter().filter(|(_, n)| *n != name) {
            assert!(
                !prompt.contains(&format!("<!-- skill:{other} -->")),
                "{name} prompt has {other}"
            );
            assert!(
                !prompt.contains(&format!("# Skill: {other}\n")),
                "{name} prompt has {other}"
            );
        }
    }
}

#[test]
fn a_second_skill_in_the_text_is_refused() {
    let a = skill_for(Stage::Fmea).unwrap().unwrap();
    let b = skill_for(Stage::Sli).unwrap().unwrap();
    assert!(check_single(a.text).is_ok());
    let both = format!("{}\n\n{}", a.text, b.text);
    assert!(matches!(
        check_single(&both),
        Err(SkillError::MoreThanOne { found: 2 })
    ));
    assert!(matches!(
        check_single("no skill here"),
        Err(SkillError::NoSkill)
    ));
    // A preamble that smuggles in a second skill marker fails the same way.
    let err = attach(Stage::Fmea, "<!-- skill:sli -->").unwrap_err();
    assert!(matches!(err, SkillError::MoreThanOne { .. }), "{err:?}");
}

#[test]
fn a_stage_without_a_skill_cannot_attach_one() {
    assert!(matches!(
        attach(Stage::Baseline, "x"),
        Err(SkillError::NoSkillForStage(Stage::Baseline))
    ));
}

#[test]
fn the_sli_skill_teaches_good_over_valid_and_boundary_first() {
    let t = skill_for(Stage::Sli).unwrap().unwrap().text;
    assert!(t.contains("good events divided by valid events"));
    assert!(t.contains("Never propose a bare percentile"));
    assert!(t.contains("boundary") && t.contains("at most three"));
}

#[test]
fn the_slo_skill_does_not_let_the_model_produce_numbers() {
    let t = skill_for(Stage::Slo).unwrap().unwrap().text;
    assert!(t.contains("You do not produce, change or round any number"));
}

#[test]
fn example_fields_that_name_core_types_deserialize_into_them() {
    use sre_core::{Comparison, Condition, EventSource, JourneyKind, SliScope, Tenet};
    let from = |v: &Value| v.clone();
    let ex = |stage| skill_for(stage).unwrap().unwrap().examples()[0].clone();

    let journey = ex(Stage::Journey);
    serde_json::from_value::<JourneyKind>(from(&journey["journey"]["kind"])).unwrap();

    let sli = &ex(Stage::Sli)["slis"][0];
    serde_json::from_value::<Tenet>(from(&sli["tenet"])).unwrap();
    serde_json::from_value::<SliScope>(from(&sli["scope"])).unwrap();
    serde_json::from_value::<EventSource>(from(&sli["valid"]["source"])).unwrap();
    for c in sli["good"]["conditions"].as_array().unwrap() {
        serde_json::from_value::<Condition>(c.clone()).unwrap();
    }
    serde_json::from_value::<Comparison>(serde_json::json!("lte")).unwrap();

    let fm = &ex(Stage::Fmea)["failure_modes"][0];
    serde_json::from_value::<Tenet>(from(&fm["tenet"])).unwrap();
}

#[test]
fn every_example_is_labelled_illustrative() {
    for (stage, name) in WITH_SKILL {
        let t = skill_for(stage).unwrap().unwrap().text;
        let examples = &t[t.find("## Worked examples").unwrap()..t.find("## References").unwrap()];
        assert!(
            examples.to_lowercase().contains("illustrative") || examples.contains("made up"),
            "{name}"
        );
    }
}
