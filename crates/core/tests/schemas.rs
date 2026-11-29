//! S0.2: JSON Schema is generated for every type and committed under `schemas/`.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code: the no-unwrap rule is for non-test I/O

//! Run with `UPDATE_SCHEMAS=1 cargo test -p core --test schemas` to regenerate.

use std::path::PathBuf;

fn schemas_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schemas")
}

/// Sort object keys recursively (arrays keep their order). Another crate in the workspace may
/// enable serde_json's `preserve_order` through Cargo feature unification, which changes key
/// order but not content; sorting makes the committed files independent of that.
fn canonical(value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k, canonical(v)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
        other => other,
    }
}

fn render(schema: &serde_json::Value) -> String {
    let mut text = serde_json::to_string_pretty(&canonical(schema.clone())).unwrap();
    text.push('\n');
    text
}

#[test]
fn schema_registry_covers_every_type() {
    let names: Vec<&str> = sre_core::schema::all().iter().map(|(n, _)| *n).collect();
    let expected = [
        "FactEnvelope",
        "Journey",
        "Step",
        "Service",
        "Component",
        "ExternalDependency",
        "FailureMode",
        "Rule",
        "Override",
        "Sli",
        "Slo",
        "Evidence",
        "Traverses",
        "Calls",
        "Has",
        "Affects",
        "MeasuredAt",
        "Detects",
        "Targets",
        "SupportedBy",
    ];
    assert_eq!(names, expected);
}

#[test]
fn committed_schemas_match_generated() {
    let update = std::env::var_os("UPDATE_SCHEMAS").is_some();
    for (name, schema) in sre_core::schema::all() {
        let path = schemas_dir().join(format!("{name}.json"));
        let generated = render(&serde_json::to_value(&schema).unwrap());
        if update {
            std::fs::write(&path, &generated).unwrap();
            continue;
        }
        let committed = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("missing {}: {e}", path.display()));
        assert_eq!(
            committed, generated,
            "{name}.json is stale; run UPDATE_SCHEMAS=1 cargo test -p core --test schemas"
        );
    }
}

fn required(schema: &serde_json::Value) -> Vec<String> {
    schema["required"]
        .as_array()
        .map(|a| a.iter().map(|v| v.as_str().unwrap().to_owned()).collect())
        .unwrap_or_default()
}

#[test]
fn envelope_schema_requires_source_and_evidence_ref() {
    let all = sre_core::schema::all();
    let (_, schema) = all.iter().find(|(n, _)| *n == "FactEnvelope").unwrap();
    let json = serde_json::to_value(schema).unwrap();
    let req = required(&json);
    for key in [
        "source",
        "confidence",
        "evidence_ref",
        "stage",
        "status",
        "created_at",
    ] {
        assert!(req.iter().any(|r| r == key), "`{key}` not required");
    }
    // commit is optional: not every fact comes from code.
    assert!(!req.iter().any(|r| r == "commit"));
    assert_eq!(
        json["properties"]["confidence"]["$ref"],
        "#/$defs/Confidence"
    );
    assert_eq!(json["$defs"]["Confidence"]["minimum"], 0.0);
    assert_eq!(json["$defs"]["Confidence"]["maximum"], 1.0);
    assert_eq!(json["$defs"]["EvidenceRef"]["minLength"], 1);
}

#[test]
fn every_node_and_edge_schema_requires_the_envelope() {
    for (name, schema) in sre_core::schema::all() {
        if name == "FactEnvelope" {
            continue;
        }
        let json = serde_json::to_value(&schema).unwrap();
        assert!(
            required(&json).iter().any(|r| r == "envelope"),
            "{name} does not require `envelope`"
        );
    }
}

#[test]
fn journey_schema_lists_the_three_kinds() {
    let all = sre_core::schema::all();
    let (_, schema) = all.iter().find(|(n, _)| *n == "Journey").unwrap();
    let text = serde_json::to_string(schema).unwrap();
    for kind in ["request_response", "data_pipeline", "storage"] {
        assert!(text.contains(kind), "Journey schema lacks `{kind}`");
    }
}
