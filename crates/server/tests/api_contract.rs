//! S0.5: the server and `api/openapi.yaml` agree. The document is the contract the UI is generated
//! from; these tests fail if either side drifts.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn doc() -> Value {
    let text = std::fs::read_to_string(root().join("api/openapi.yaml")).expect("api/openapi.yaml");
    serde_yaml_ng::from_str(&text).expect("openapi.yaml is valid YAML")
}

/// Every operation as (METHOD, path) -> operation object.
fn operations(doc: &Value) -> BTreeMap<(String, String), Value> {
    let mut out = BTreeMap::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for method in METHODS {
            if let Some(op) = item.get(method) {
                out.insert((method.to_uppercase(), path.clone()), op.clone());
            }
        }
    }
    out
}

fn pointer<'a>(doc: &'a Value, reference: &str) -> &'a Value {
    let pointer = reference.strip_prefix('#').expect("local $ref only");
    doc.pointer(pointer)
        .unwrap_or_else(|| panic!("unresolved $ref {reference}"))
}

/// Follow a single `$ref` (responses, request bodies, parameters).
fn deref<'a>(doc: &'a Value, value: &'a Value) -> &'a Value {
    match value.get("$ref").and_then(Value::as_str) {
        Some(r) => deref(doc, pointer(doc, r)),
        None => value,
    }
}

/// A JSON Schema validator for `schema`, which may use `$ref`s into the document's components.
fn validator(doc: &Value, schema: &Value) -> jsonschema::Validator {
    let mut wrapped = schema.as_object().cloned().unwrap_or_default();
    wrapped.insert("components".into(), doc["components"].clone());
    jsonschema::validator_for(&Value::Object(wrapped)).expect("schema compiles")
}

fn json_content<'a>(doc: &'a Value, response_or_body: &'a Value) -> Option<&'a Value> {
    deref(doc, response_or_body).pointer("/content/application~1json")
}

fn all_refs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if k == "$ref" {
                    out.push(v.as_str().unwrap().to_owned());
                } else {
                    all_refs(v, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|v| all_refs(v, out)),
        _ => {}
    }
}

fn sample(name: &str) -> &'static str {
    match name {
        "projectId" => "p1",
        "journeyId" => "j1",
        "stage" => "topology",
        "step" => "topology",
        "failureModeId" => "fm1",
        "sliId" => "sli1",
        "sloId" => "slo1",
        "simulationId" => "sim1",
        "serviceId" => "svc1",
        "runId" => "run1",
        "evidenceId" => "ev1",
        "componentId" => "component1",
        "ruleId" => "rule1",
        "position" => "1",
        "providerId" => "openai",
        other => panic!("no sample value for path parameter `{other}`"),
    }
}

fn concrete_path(template: &str) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let end = rest.find('}').unwrap();
        out.push_str(sample(&rest[start + 1..end]));
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

#[test]
fn document_is_a_wellformed_openapi_31_contract() {
    let doc = doc();
    assert!(doc["openapi"].as_str().unwrap().starts_with("3.1"));
    assert!(doc["info"]["title"].is_string() && doc["info"]["version"].is_string());
    // Every $ref resolves.
    let mut refs = Vec::new();
    all_refs(&doc, &mut refs);
    for r in &refs {
        pointer(&doc, r);
    }
    // Every operation has a unique operationId, a summary, and the shared error response.
    let mut ids = BTreeSet::new();
    for ((method, path), op) in operations(&doc) {
        let id = op["operationId"]
            .as_str()
            .unwrap_or_else(|| panic!("{method} {path}: no operationId"));
        assert!(ids.insert(id.to_owned()), "duplicate operationId {id}");
        assert!(op["summary"].is_string(), "{id}: no summary");
        let default = deref(&doc, &op["responses"]["default"]);
        let schema_ref = default.pointer("/content/application~1json/schema/$ref");
        assert_eq!(
            schema_ref,
            Some(&json!("#/components/schemas/Error")),
            "{id}: default is not the Error shape"
        );
        // Every path parameter in the template is declared.
        let declared: BTreeSet<String> = op["parameters"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(
                doc["paths"][&path]["parameters"]
                    .as_array()
                    .into_iter()
                    .flatten(),
            )
            .map(|p| deref(&doc, p)["name"].as_str().unwrap().to_owned())
            .collect();
        for segment in path.split('/').filter(|s| s.starts_with('{')) {
            let name = segment.trim_matches(|c| c == '{' || c == '}');
            assert!(
                declared.contains(name),
                "{id}: path parameter `{name}` not declared"
            );
        }
    }
}

#[test]
fn error_shape_is_code_message_detail() {
    let doc = doc();
    let error = &doc["components"]["schemas"]["Error"];
    assert_eq!(error["required"], json!(["code", "message", "detail"]));
    assert_eq!(error["properties"]["code"]["type"], "string");
    assert_eq!(error["properties"]["message"]["type"], "string");
    assert!(error["properties"].get("detail").is_some());
}

#[test]
fn document_covers_every_area_the_backlog_names() {
    let doc = doc();
    let ops = operations(&doc);
    let has =
        |method: &str, fragment: &str| ops.keys().any(|(m, p)| m == method && p.contains(fragment));
    // projects, journeys
    assert!(has("GET", "/projects") && has("POST", "/projects"));
    assert!(has("GET", "/journey") && has("PUT", "/journey"));
    // stages: start, status, result, approve, reject
    assert!(has("POST", "/stages/{stage}/start"));
    assert!(has("GET", "/stages/{stage}") && has("GET", "/stages"));
    assert!(has("GET", "/stages/{stage}/result"));
    assert!(has("POST", "/stages/{stage}/approve"));
    assert!(has("POST", "/stages/{stage}/reject"));
    // graph: topology, service view
    assert!(has("GET", "/graph/topology"));
    assert!(has("GET", "/service-view"));
    // FMEA, SLIs, simulations, SLOs, dashboard, metrics, exports
    assert!(has("GET", "/fmea"));
    assert!(has("GET", "/slis"));
    assert!(has("POST", "/simulations") && has("GET", "/simulations/{simulationId}"));
    assert!(has("GET", "/slos") && has("POST", "/slos"));
    assert!(has("GET", "/dashboard"));
    assert!(has("GET", "/runs") && has("PATCH", "/runs/{runId}"));
    assert!(has("GET", "/runs/{runId}/metrics"));
    assert!(has("GET", "/evidence/{evidenceId}"));
    assert!(has("GET", "/export"));
}

#[test]
fn server_routes_and_document_operations_are_the_same_set() {
    let doc = doc();
    let documented: BTreeMap<(String, String), String> = operations(&doc)
        .into_iter()
        .map(|(k, op)| (k, op["operationId"].as_str().unwrap().to_owned()))
        .collect();
    let registered: BTreeMap<(String, String), String> = server::ROUTES
        .iter()
        .map(|r| {
            (
                (r.method.to_owned(), r.path.to_owned()),
                r.operation_id.to_owned(),
            )
        })
        .collect();
    assert_eq!(
        registered.len(),
        server::ROUTES.len(),
        "a route is registered twice"
    );
    let missing_in_doc: Vec<_> = registered
        .keys()
        .filter(|k| !documented.contains_key(*k))
        .collect();
    let missing_in_server: Vec<_> = documented
        .keys()
        .filter(|k| !registered.contains_key(*k))
        .collect();
    assert!(
        missing_in_doc.is_empty(),
        "routes not in openapi.yaml: {missing_in_doc:?}"
    );
    assert!(
        missing_in_server.is_empty(),
        "operations without a route: {missing_in_server:?}"
    );
    assert_eq!(registered, documented, "operationIds differ");
}

async fn call(
    method: &str,
    uri: &str,
    body: Option<&Value>,
) -> (StatusCode, String, Vec<u8>, axum::http::HeaderMap) {
    let mut req = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let response = server::app()
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let content_type = headers
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    (
        status,
        content_type,
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
        headers,
    )
}

#[tokio::test]
async fn every_route_answers_with_a_documented_status_and_a_body_that_matches_its_schema() {
    let doc = doc();
    for ((method, path), op) in operations(&doc) {
        let id = op["operationId"].as_str().unwrap();
        let mut uri = concrete_path(&path);
        // Required query parameters get their example (or first enum value).
        let mut query = Vec::new();
        for p in op["parameters"].as_array().into_iter().flatten() {
            let p = deref(&doc, p);
            if p["in"] == "query" && p["required"] == true {
                let value = p
                    .get("example")
                    .or_else(|| p["schema"]["enum"].get(0))
                    .expect("query example");
                query.push(format!(
                    "{}={}",
                    p["name"].as_str().unwrap(),
                    value.as_str().unwrap()
                ));
            }
        }
        if !query.is_empty() {
            uri = format!("{uri}?{}", query.join("&"));
        }
        let request_example = op
            .get("requestBody")
            .and_then(|b| json_content(&doc, b))
            .map(|c| c["example"].clone());
        let (status, content_type, body, _) = call(&method, &uri, request_example.as_ref()).await;

        // `x-status: contract-only` is authoritative: such a route answers 501 and nothing else,
        // and a route that is built must not answer 501. When an epic builds a route it removes
        // the marker, and from then on this test also requires its answer to match the schema.
        let contract_only = op["x-status"] == "contract-only";
        assert_eq!(
            status == StatusCode::NOT_IMPLEMENTED,
            contract_only,
            "{id}: x-status is {:?} but the server answered {status}",
            op["x-status"]
        );

        let responses = op["responses"].as_object().unwrap();
        let declared = responses
            .get(status.as_str())
            .or_else(|| responses.get("default"))
            .unwrap_or_else(|| panic!("{id}: status {status} is not documented"));
        let content = deref(&doc, declared)
            .get("content")
            .and_then(Value::as_object);
        match content {
            None => assert!(
                body.is_empty(),
                "{id}: documented without a body but returned one"
            ),
            Some(content) => {
                assert!(
                    content.keys().any(|k| content_type.starts_with(k.as_str())),
                    "{id}: content type `{content_type}` not among {:?}",
                    content.keys().collect::<Vec<_>>()
                );
                if content_type.starts_with("application/json") {
                    let instance: Value = serde_json::from_slice(&body).unwrap();
                    let schema = &content["application/json"]["schema"];
                    let v = validator(&doc, schema);
                    let errors: Vec<String> =
                        v.iter_errors(&instance).map(|e| e.to_string()).collect();
                    assert!(
                        errors.is_empty(),
                        "{id} ({status}): body does not match schema: {errors:?}\n{instance}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn every_json_example_validates_against_its_schema_and_every_success_has_one() {
    let doc = doc();
    for ((method, path), op) in operations(&doc) {
        let id = op["operationId"].as_str().unwrap();
        let mut targets: Vec<(String, &Value)> = Vec::new();
        if let Some(c) = op.get("requestBody").and_then(|b| json_content(&doc, b)) {
            targets.push((format!("{id} request body"), c));
        }
        for (code, response) in op["responses"].as_object().unwrap() {
            if let Some(c) = json_content(&doc, response) {
                if code.starts_with('2') {
                    assert!(
                        c.get("example").is_some(),
                        "{id} {code}: success response has no example"
                    );
                }
                targets.push((format!("{id} {code}"), c));
            }
        }
        for (what, content) in targets {
            let Some(example) = content.get("example") else {
                continue;
            };
            let v = validator(&doc, &content["schema"]);
            let errors: Vec<String> = v.iter_errors(example).map(|e| e.to_string()).collect();
            assert!(
                errors.is_empty(),
                "{method} {path}: {what}: example does not match schema: {errors:?}"
            );
        }
    }
    // The shared error response too.
    let error = &doc["components"]["schemas"]["Error"];
    let v = validator(&doc, &json!({"$ref": "#/components/schemas/Error"}));
    assert!(v.is_valid(&json!({"code": "x", "message": "y", "detail": null})));
    assert!(
        !v.is_valid(&json!({"code": "x", "message": "y"})),
        "detail must be present: {error}"
    );
}

#[tokio::test]
async fn unknown_routes_and_wrong_methods_use_the_error_shape() {
    let doc = doc();
    let v = validator(&doc, &json!({"$ref": "#/components/schemas/Error"}));

    let (status, content_type, body, _) = call("GET", "/api/no-such-thing", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(content_type.starts_with("application/json"));
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(v.is_valid(&json), "{json}");
    assert_eq!(json["code"], "not_found");

    let (status, content_type, body, _) = call("DELETE", "/api/projects", None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(content_type.starts_with("application/json"));
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(v.is_valid(&json), "{json}");
    assert_eq!(json["code"], "method_not_allowed");
}

#[tokio::test]
async fn data_routes_that_are_not_built_yet_say_so_in_the_error_shape() {
    let (status, _, body, _) = call("GET", "/api/projects/p1/runs", None).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["code"], "not_implemented");
    assert_eq!(json["detail"]["operation_id"], "listRuns");
}

const BEGIN: &str = "    # --- BEGIN generated from schemas/";
const END: &str = "    # --- END generated ---";

/// Rewrite `#/$defs/X` references to point into the API document's components.
fn rewrite_refs(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| match (k.as_str(), v) {
                    ("$ref", Value::String(s)) => (
                        k.clone(),
                        Value::String(s.replace("#/$defs/", "#/components/schemas/")),
                    ),
                    _ => (k.clone(), rewrite_refs(v)),
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(rewrite_refs).collect()),
        other => other.clone(),
    }
}

/// Sort object keys recursively (arrays keep their order). Another crate in the workspace may
/// turn on serde_json's `preserve_order`, whose `Map::remove` reorders keys; sorting makes the
/// generated section the same whichever crates are in the build.
fn sorted(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut entries: Vec<_> = m.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().map(|(k, v)| (k, sorted(v))).collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(sorted).collect()),
        other => other,
    }
}

/// Ignore prose and key order when comparing schemas.
fn normalise(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| {
                    !matches!(k.as_str(), "description" | "title" | "$schema" | "$defs")
                })
                .map(|(k, v)| (k.clone(), normalise(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(normalise).collect()),
        other => other.clone(),
    }
}

/// Every `core` type (and the types it uses) as an OpenAPI component, from `schemas/`.
fn core_components() -> BTreeMap<String, Value> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(root().join("schemas"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let mut out: BTreeMap<String, Value> = BTreeMap::new();
    let mut put = |name: String, schema: Value| {
        if let Some(existing) = out.get(&name) {
            assert_eq!(
                normalise(existing),
                normalise(&schema),
                "`{name}` is defined two ways in schemas/"
            );
        }
        out.insert(name, schema);
    };
    for path in files {
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let schema: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let mut top = schema.as_object().unwrap().clone();
        let defs = top.remove("$defs");
        top.remove("$schema");
        top.remove("title");
        put(name, sorted(rewrite_refs(&Value::Object(top))));
        if let Some(Value::Object(defs)) = defs {
            for (n, d) in defs {
                put(n, sorted(rewrite_refs(&d)));
            }
        }
    }
    out
}

fn generated_section() -> String {
    serde_yaml_ng::to_string(&core_components())
        .unwrap()
        .lines()
        .map(|l| format!("    {l}\n"))
        .collect()
}

/// The `core` types in the API are generated from `schemas/`, so the two cannot drift. Regenerate
/// with `UPDATE_API_SCHEMAS=1 cargo test -p server --test api_contract`.
#[test]
fn api_copies_of_core_types_match_the_committed_schemas() {
    let path = root().join("api/openapi.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    let begin = text.find(BEGIN).expect("BEGIN marker in openapi.yaml");
    let begin_end = begin + text[begin..].find('\n').unwrap() + 1;
    let end = text.find(END).expect("END marker in openapi.yaml");
    let wanted = generated_section();
    if std::env::var_os("UPDATE_API_SCHEMAS").is_some() {
        std::fs::write(
            &path,
            format!("{}{}{}", &text[..begin_end], wanted, &text[end..]),
        )
        .unwrap();
        return;
    }
    assert_eq!(
        &text[begin_end..end],
        wanted,
        "the generated section of openapi.yaml is stale; run UPDATE_API_SCHEMAS=1 cargo test -p server --test api_contract"
    );
    let doc = doc();
    for (name, schema) in core_components() {
        assert_eq!(
            normalise(&doc["components"]["schemas"][&name]),
            normalise(&schema),
            "{name}"
        );
    }
}

/// R6: an SLI is good events over valid events. The type system and schema require at least one
/// good-event condition, so a specification with none (a bare percentile) is not a valid SLI.
#[test]
fn an_sli_with_no_good_event_conditions_is_not_valid_against_the_api_schema() {
    let doc = doc();
    let sli = doc["x-examples"]["sli-core"].clone();
    let v = validator(&doc, &json!({"$ref": "#/components/schemas/Sli"}));
    assert!(
        v.is_valid(&sli),
        "the example SLI must be valid: {:?}",
        v.iter_errors(&sli)
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );
    let mut bare = sli.clone();
    bare["good"]["conditions"] = json!([]);
    assert!(
        !v.is_valid(&bare),
        "an SLI with no good-event conditions was accepted"
    );
    let mut percentile = sli;
    percentile["good"]["conditions"] = json!([{"field": "duration_ms", "op": "p99", "value": 300}]);
    assert!(
        !v.is_valid(&percentile),
        "a percentile operator was accepted"
    );
}

/// R12: nothing in the API can carry a key or other secret to the browser.
#[test]
fn no_schema_has_a_field_that_could_hold_a_secret() {
    fn names(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                if let Some(Value::Object(props)) = m.get("properties") {
                    out.extend(props.keys().cloned());
                }
                m.values().for_each(|v| names(v, out));
            }
            Value::Array(a) => a.iter().for_each(|v| names(v, out)),
            _ => {}
        }
    }
    // The one exception, made on purpose (the owner chose to type provider keys into Settings, as
    // in the `fmea-automation` repository): the request body that carries a key IN. It is allowed
    // only as a write-only field of that one schema, and that schema may appear only in a request
    // body: no response and no other schema can ever hold a key (R12). Checked below.
    const SECRET_IN: (&str, &str) = ("ProviderKeyBody", "api_key");
    let doc = doc();
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    let mut total = 0;
    for (schema, body) in schemas {
        let mut fields = Vec::new();
        names(body, &mut fields);
        total += fields.len();
        for f in fields {
            if (schema.as_str(), f.as_str()) == SECRET_IN {
                continue;
            }
            let lower = f.to_lowercase();
            let secretish = [
                "api_key",
                "apikey",
                "secret",
                "password",
                "passwd",
                "credential",
                "authorization",
                "bearer",
                "private_key",
                "access_key",
            ]
            .iter()
            .any(|w| lower.contains(w));
            assert!(
                !secretish,
                "schema field `{schema}.{f}` looks like it could carry a secret"
            );
        }
    }
    assert!(total > 100);

    // The exception is write-only...
    assert_eq!(
        doc["components"]["schemas"][SECRET_IN.0]["properties"][SECRET_IN.1]["writeOnly"], true,
        "the key field must be marked writeOnly"
    );
    // ...and the schema is used for nothing but a request body.
    let others = {
        let mut copy = schemas.clone();
        copy.remove(SECRET_IN.0);
        serde_json::to_string(&copy).unwrap()
    };
    assert!(
        !others.contains(SECRET_IN.0),
        "another schema refers to {}",
        SECRET_IN.0
    );
    for (path, item) in doc["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            if let Some(responses) = op.get("responses") {
                assert!(
                    !serde_json::to_string(responses)
                        .unwrap()
                        .contains(SECRET_IN.0),
                    "{method} {path} answers with {}",
                    SECRET_IN.0
                );
            }
        }
    }
}
