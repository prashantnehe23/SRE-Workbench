//! S0.7: the golden fixture. Every later stage is tested offline against it, so it must be what it
//! claims to be: the demo at a pinned commit, a real OTLP trace export covering at least 200
//! checkout journeys, and a person-written answer key that matches those traces.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use serde_json::Value;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/otel-demo")
}

fn read(name: &str) -> String {
    std::fs::read_to_string(dir().join(name))
        .unwrap_or_else(|e| panic!("fixtures/otel-demo/{name}: {e}"))
}

struct Span {
    trace: String,
    id: String,
    parent: String,
    name: String,
    kind: u64,
    service: String,
    /// Trace ids this span is linked to (consumers are joined to producers by links, not parents).
    links: Vec<String>,
}

fn spans() -> Vec<Span> {
    let doc: Value =
        serde_json::from_str(&read("traces.otlp.json")).expect("traces.otlp.json is JSON");
    let mut out = Vec::new();
    for rs in doc["resourceSpans"]
        .as_array()
        .expect("resourceSpans array")
    {
        let service = rs["resource"]["attributes"]
            .as_array()
            .and_then(|a| a.iter().find(|kv| kv["key"] == "service.name"))
            .and_then(|kv| kv["value"]["stringValue"].as_str())
            .unwrap_or("")
            .to_owned();
        for scope in rs["scopeSpans"].as_array().into_iter().flatten() {
            for s in scope["spans"].as_array().into_iter().flatten() {
                out.push(Span {
                    trace: s["traceId"].as_str().unwrap_or("").to_owned(),
                    id: s["spanId"].as_str().unwrap_or("").to_owned(),
                    parent: s["parentSpanId"].as_str().unwrap_or("").to_owned(),
                    name: s["name"].as_str().unwrap_or("").to_owned(),
                    kind: s["kind"].as_u64().unwrap_or(0),
                    service: service.clone(),
                    links: s["links"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|l| l["traceId"].as_str().map(str::to_owned))
                        .collect(),
                });
            }
        }
    }
    out
}

/// Trace ids of journeys that reached the checkout service's PlaceOrder call.
fn checkout_traces(spans: &[Span]) -> BTreeSet<String> {
    spans
        .iter()
        .filter(|s| s.service == "checkout" && s.name.contains("PlaceOrder"))
        .map(|s| s.trace.clone())
        .collect()
}

fn key() -> Value {
    serde_yaml_ng::from_str(&read("answer-key.yaml")).expect("answer-key.yaml is YAML")
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap_or(&vec![])
        .iter()
        .filter_map(|x| x.as_str().map(str::to_owned))
        .collect()
}

#[test]
fn the_fixture_is_pinned_and_says_where_its_traces_came_from() {
    let commit = read("COMMIT");
    let commit = commit.trim();
    assert!(
        commit.len() == 40 && commit.chars().all(|c| c.is_ascii_hexdigit()),
        "COMMIT must be a full SHA: {commit}"
    );
    let origin = read("ORIGIN");
    assert!(
        ["recorded", "synthetic"].contains(&origin.trim()),
        "ORIGIN must be `recorded` or `synthetic`: {origin}"
    );
    // The repository itself is git-ignored and fetched by scripts/fetch-fixture.sh; when it is
    // present it must be the pinned commit and hold the compose and proto files.
    let repo = dir().join("repo");
    if repo.join(".git").exists() {
        let head = std::fs::read_to_string(repo.join(".git/HEAD")).unwrap();
        let sha = if let Some(r) = head.trim().strip_prefix("ref: ") {
            std::fs::read_to_string(repo.join(".git").join(r)).unwrap_or_default()
        } else {
            head
        };
        assert_eq!(
            sha.trim(),
            commit,
            "fixtures/otel-demo/repo is not at the pinned commit"
        );
        assert!(
            repo.join("docker-compose.yml").exists() || repo.join("compose.yaml").exists(),
            "no compose file in the fixture repository"
        );
        assert!(
            repo.join("pb/demo.proto").exists(),
            "no demo.proto in the fixture repository"
        );
    }
}

#[test]
fn the_trace_export_is_valid_otlp_json() {
    let spans = spans();
    assert!(spans.len() > 1000, "only {} spans", spans.len());
    for s in &spans {
        assert_eq!(s.trace.len(), 32, "trace id: {}", s.trace);
        assert_eq!(s.id.len(), 16, "span id: {}", s.id);
        assert!(
            s.parent.is_empty() || s.parent.len() == 16,
            "parent id: {}",
            s.parent
        );
        assert!(
            !s.service.is_empty(),
            "span `{}` has no service.name",
            s.name
        );
    }
    let unique: BTreeSet<_> = spans.iter().map(|s| (&s.trace, &s.id)).collect();
    assert_eq!(
        unique.len(),
        spans.len(),
        "duplicate (trace id, span id) pairs in the export"
    );
}

#[test]
fn the_trace_export_covers_at_least_200_checkout_journeys() {
    let spans = spans();
    let n = checkout_traces(&spans).len();
    assert!(n >= 200, "only {n} checkout journeys in the export");
}

#[test]
fn the_export_is_small_enough_to_keep_in_the_repository() {
    let bytes = std::fs::metadata(dir().join("traces.otlp.json"))
        .unwrap()
        .len();
    // Plain JSON so ordinary tools and the S3.2 importer read it; git stores it at a fraction of this.
    assert!(
        bytes < 60 * 1024 * 1024,
        "traces.otlp.json is {} MiB",
        bytes / 1024 / 1024
    );
}

#[test]
fn the_answer_key_has_every_part_the_story_asks_for() {
    let k = key();
    assert!(
        k["journey"]["entry_point"].is_string(),
        "journey.entry_point"
    );
    let services = strings(&k["services"]);
    for must in ["checkout", "payment"] {
        assert!(
            services.iter().any(|s| s == must),
            "expected service `{must}` missing from the key"
        );
    }
    let sync = k["edges"]["sync"].as_array().expect("edges.sync");
    assert!(
        sync.iter()
            .any(|e| e["from"] == "checkout" && e["to"] == "payment"),
        "the checkout -> payment synchronous edge must be in the key"
    );
    let consumers = strings(&k["edges"]["async"]["consumers"]);
    assert!(
        consumers.len() >= 2,
        "expected the queue's asynchronous consumers: {consumers:?}"
    );
    assert!(
        k["edges"]["async"]["queue"].is_string(),
        "edges.async.queue"
    );
    let modes = k["failure_modes"].as_array().expect("failure_modes");
    assert!(
        modes.len() >= 5,
        "need at least 5 expected failure modes, found {}",
        modes.len()
    );
    for m in modes {
        for field in ["id", "component", "mode", "effect", "evidence"] {
            assert!(
                m[field].is_string() && !m[field].as_str().unwrap().is_empty(),
                "failure mode {m:?} lacks `{field}`"
            );
        }
    }
    let ids: BTreeSet<_> = modes.iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), modes.len(), "failure mode ids must be unique");
    assert!(
        k["reviewed_by"].is_string(),
        "the key says who reviewed it (a person writes and reviews it)"
    );
}

#[test]
fn the_answer_key_matches_the_recorded_traces() {
    let spans = spans();
    let journey = checkout_traces(&spans);
    let k = key();
    let by_id: HashMap<(&str, &str), &Span> = spans
        .iter()
        .map(|s| ((s.trace.as_str(), s.id.as_str()), s))
        .collect();

    // Every service the key expects on the checkout journey appears in those traces, or in a trace
    // that a checkout trace is linked to (the Kafka consumers run in their own traces).
    let mut seen: BTreeSet<&str> = spans
        .iter()
        .filter(|s| journey.contains(&s.trace))
        .map(|s| s.service.as_str())
        .collect();
    seen.extend(
        spans
            .iter()
            .filter(|s| s.links.iter().any(|t| journey.contains(t)))
            .map(|s| s.service.as_str()),
    );
    for service in strings(&k["services"]) {
        assert!(
            seen.contains(service.as_str()),
            "`{service}` is in the key but absent from the checkout traces; seen: {seen:?}"
        );
    }

    // Every synchronous edge in the key is visible as a parent-child call across services.
    let mut observed: BTreeMap<(String, String), usize> = BTreeMap::new();
    for s in spans
        .iter()
        .filter(|s| journey.contains(&s.trace) && !s.parent.is_empty())
    {
        if let Some(parent) = by_id.get(&(s.trace.as_str(), s.parent.as_str()))
            && parent.service != s.service
        {
            *observed
                .entry((parent.service.clone(), s.service.clone()))
                .or_default() += 1;
        }
    }
    for e in k["edges"]["sync"].as_array().unwrap() {
        let (from, to) = (
            e["from"].as_str().unwrap().to_owned(),
            e["to"].as_str().unwrap().to_owned(),
        );
        let n = observed
            .get(&(from.clone(), to.clone()))
            .copied()
            .unwrap_or(0);
        assert!(
            n >= 100,
            "{from} -> {to} is in the key but was observed only {n} times in checkout traces"
        );
    }

    // The queue: checkout emits a producer span for the topic inside its own trace...
    let topic = k["edges"]["async"]["topic"]
        .as_str()
        .expect("edges.async.topic");
    let producer = k["edges"]["async"]["producer"]
        .as_str()
        .expect("edges.async.producer");
    let published = spans
        .iter()
        .filter(|s| {
            s.service == producer
                && s.kind == 4
                && s.name.contains(topic)
                && journey.contains(&s.trace)
        })
        .count();
    assert!(
        published >= 100,
        "`{producer}` has only {published} producer spans for `{topic}` in checkout traces"
    );

    // ...and every asynchronous consumer did consumer work (span kind 5) linked back to a checkout
    // trace. In the demo the consumer's span is in its own trace and joined by a span link, not a
    // parent: derivation of async edges (S3.4) and the journey projection (S5.1) must follow links.
    for consumer in strings(&k["edges"]["async"]["consumers"]) {
        let linked = spans
            .iter()
            .filter(|s| {
                s.service == consumer && s.kind == 5 && s.links.iter().any(|t| journey.contains(t))
            })
            .count();
        assert!(
            linked >= 100,
            "async consumer `{consumer}` has only {linked} consumer spans linked to checkout traces"
        );
    }
}

#[test]
fn failure_mode_evidence_points_at_files_in_the_demo_repository() {
    let repo = dir().join("repo");
    if !repo.join(".git").exists() {
        eprintln!("fixture repository not fetched: skipping");
        return;
    }
    for m in key()["failure_modes"].as_array().unwrap() {
        let evidence = m["evidence"].as_str().unwrap();
        let path = evidence.split(':').next().unwrap();
        assert!(
            repo.join(path).exists(),
            "evidence `{evidence}` for `{}` does not exist in the repository",
            m["id"]
        );
    }
}

#[test]
fn the_readme_explains_how_the_trace_export_was_produced() {
    let readme = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/README.md"),
    )
    .unwrap();
    let commit = read("COMMIT");
    for needle in [
        "Trace export",
        "load generator",
        "collector",
        "answer-key.yaml",
        commit.trim(),
    ] {
        assert!(
            readme.contains(needle),
            "fixtures/README.md does not mention `{needle}`"
        );
    }
}
