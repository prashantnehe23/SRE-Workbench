//! S9.5: an agreed SLO as OpenSLO YAML and Prometheus rules (R15), with the three burn-rate alerts
//! and a label when simulation backs it (R8).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::{NodeKind, NodeRecord};
use http_body_util::BodyExt;
use rusqlite::Connection;
use serde_json::{Value, json};
use server::workspace::{FsWorkspace, Workspace};
use sre_core::redact::Redactor;
use sre_core::{
    Comparison, Condition, ConditionValue, Confidence, EventSource, EvidenceRef, FactEnvelope,
    GoodEvents, Id, Scalar, Sli, SliScope, Source, Stage, Status, Tenet, Threshold, Timestamp,
    ValidEvents,
};
use tower::ServiceExt;

const SLI: &str = "sli:web.buy.latency";
const SLO: &str = "slo:web.buy.latency";

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn sli(status: Status) -> Sli {
    let cond = |field: &str, op, v| Condition {
        field: field.into(),
        op,
        value: ConditionValue::One(v),
    };
    let mut s = Sli {
        id: Id::new(SLI).unwrap(),
        name: "Buy latency".into(),
        tenet: Tenet::Latency,
        scope: SliScope::Boundary,
        valid: ValidEvents {
            description: "buy requests".into(),
            source: EventSource::Span,
            service: "web".into(),
            name: "POST /buy".into(),
            filters: vec![],
        },
        good: GoodEvents {
            description: "answered in time".into(),
            conditions: vec![cond("duration_ms", Comparison::Lte, Scalar::Number(500.0))],
        },
        threshold: Some(Threshold {
            value: 500.0,
            unit: "ms".into(),
        }),
        envelope: FactEnvelope::new(
            Source::Llm,
            Confidence::new(0.6).unwrap(),
            EvidenceRef::new("evidence:x").unwrap(),
            Stage::Sli,
            Timestamp(1),
        ),
    };
    s.envelope.status = status;
    s
}

struct World {
    _dir: tempfile::TempDir,
    ws: Arc<FsWorkspace>,
    app: Router,
    project: String,
}

impl World {
    fn conn(&self) -> Connection {
        Connection::open(self.ws.db_path()).unwrap()
    }
    fn slos(&self) -> String {
        format!("/api/projects/{}/slos", self.project)
    }
    fn slo(&self, id: &str) -> String {
        format!("{}/{}", self.slos(), id.replace(':', "%3A"))
    }
    async fn create(&self, body: Value) -> (StatusCode, Value) {
        call(&self.app, "POST", &self.slos(), Some(body)).await
    }
}

async fn world(sli_status: Status) -> World {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    let (_, p) = call(&app, "POST", "/api/projects", Some(json!({"name": "Demo"}))).await;
    let project = p["id"].as_str().unwrap().to_owned();
    ws.project_gate_for_journey(&project, 1).unwrap();
    let s = sli(sli_status);
    ws.project_graph(&project)
        .unwrap()
        .upsert_node(&NodeRecord::new(NodeKind::Sli, &s.id, &s).unwrap())
        .unwrap();
    World {
        _dir: dir,
        ws,
        app,
        project,
    }
}

fn body() -> Value {
    json!({"sli_id": SLI, "target": 0.995, "approvals": [
        {"name": "Alex Rivera", "role": "sre"},
        {"name": "Sam Okafor", "role": "business"}
    ]})
}

/// A world with the SLO already agreed.
async fn agreed() -> World {
    let w = world(Status::Approved).await;
    let (s, v) = w.create(body()).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    w
}

impl World {
    fn export_uri(&self, format: &str) -> String {
        format!("{}/export?format={format}", self.slo(SLO))
    }
    /// The status, content type and body text of an export.
    async fn export(&self, uri: &str) -> (StatusCode, String, String) {
        let res = self
            .app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let ct = res
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, ct, String::from_utf8(bytes.to_vec()).unwrap())
    }
    async fn text(&self, format: &str) -> String {
        let (s, _, t) = self.export(&self.export_uri(format)).await;
        assert_eq!(s, StatusCode::OK, "{t}");
        t
    }
    fn set_origin(&self, origin: &str) {
        self.conn()
            .execute("UPDATE slo_records SET origin = ?1", [origin])
            .unwrap();
    }
}

/// A world whose SLI is `s`, with the SLO already agreed.
async fn agreed_with(s: Sli) -> World {
    let w = world(Status::Approved).await;
    w.ws.project_graph(&w.project)
        .unwrap()
        .upsert_node(&NodeRecord::new(NodeKind::Sli, &s.id, &s).unwrap())
        .unwrap();
    let (st, v) = w.create(body()).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    w
}

fn schema(name: &str) -> jsonschema::Validator {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../schemas/export")
        .join(name);
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    jsonschema::validator_for(&v).unwrap()
}

fn docs(text: &str) -> Vec<Value> {
    use serde::Deserialize;
    serde_yaml_ng::Deserializer::from_str(text)
        .map(|d| Value::deserialize(d).unwrap())
        .collect()
}

fn doc_of<'a>(docs: &'a [Value], kind: &str) -> &'a Value {
    docs.iter()
        .find(|d| d["kind"] == kind)
        .unwrap_or_else(|| panic!("no {kind} in {docs:?}"))
}

#[tokio::test]
async fn openslo_has_the_slo_and_its_three_burn_rate_conditions_and_passes_the_schema() {
    let w = agreed().await;
    let (s, ct, text) = w.export(&w.export_uri("openslo")).await;
    assert_eq!(s, StatusCode::OK, "{text}");
    assert!(ct.starts_with("application/yaml"), "{ct}");
    let docs = docs(&text);
    assert_eq!(docs.len(), 2, "{text}");
    let v = schema("openslo-v1.schema.json");
    for d in &docs {
        assert!(
            v.is_valid(d),
            "{:?}\n{text}",
            v.iter_errors(d).map(|e| e.to_string()).collect::<Vec<_>>()
        );
    }
    let slo = doc_of(&docs, "SLO");
    assert_eq!(slo["apiVersion"], "openslo/v1");
    assert_eq!(slo["spec"]["service"], "web");
    assert_eq!(slo["spec"]["objectives"][0]["target"], 0.995);
    assert_eq!(slo["spec"]["timeWindow"][0]["duration"], "30d");
    assert_eq!(slo["spec"]["timeWindow"][0]["isRolling"], true);
    let ratio = &slo["spec"]["indicator"]["spec"]["ratioMetric"];
    let good = ratio["good"]["metricSource"]["spec"]["query"]
        .as_str()
        .unwrap();
    let total = ratio["total"]["metricSource"]["spec"]["query"]
        .as_str()
        .unwrap();
    assert!(
        good.contains("duration_milliseconds_bucket") && good.contains("le=\"500\""),
        "{good}"
    );
    assert!(
        good.contains("service_name=\"web\"") && good.contains("span_name=\"POST /buy\""),
        "{good}"
    );
    assert!(
        total.contains("calls_total") && !total.contains("le="),
        "{total}"
    );
    // The three alert conditions, in the standard order.
    let policy = doc_of(&docs, "AlertPolicy");
    let want = [
        (14.4, "1h", "page"),
        (6.0, "6h", "page"),
        (1.0, "3d", "ticket"),
    ];
    let conds = policy["spec"]["conditions"].as_array().unwrap();
    assert_eq!(conds.len(), 3);
    for (c, (rate, window, sev)) in conds.iter().zip(want) {
        assert_eq!(c["spec"]["condition"]["threshold"], rate, "{c}");
        assert_eq!(c["spec"]["condition"]["lookbackWindow"], window, "{c}");
        assert_eq!(c["spec"]["severity"], sev, "{c}");
    }
    assert_eq!(slo["spec"]["alertPolicies"][0], policy["metadata"]["name"]);
    // OpenSLO v1 has one lookback window per condition, so the confirming window is in the words.
    for (c, short) in conds.iter().zip(["5m", "30m", "6h"]) {
        let d = c["spec"]["description"].as_str().unwrap();
        assert!(d.ends_with(&format!("confirmed over {short}.")), "{d}");
    }
}

#[tokio::test]
async fn prometheus_rules_have_recording_rules_and_three_alerts_with_both_windows_and_pass_the_schema()
 {
    let w = agreed().await;
    let text = w.text("prometheus").await;
    let doc: Value = serde_yaml_ng::from_str(&text).unwrap();
    let v = schema("prometheus-rules.schema.json");
    assert!(
        v.is_valid(&doc),
        "{:?}\n{text}",
        v.iter_errors(&doc)
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );
    let rules = doc["groups"][0]["rules"].as_array().unwrap();
    // One recording rule per distinct window: 5m, 30m, 1h, 6h, 3d.
    let recorded: Vec<&str> = rules.iter().filter_map(|r| r["record"].as_str()).collect();
    assert_eq!(
        recorded,
        [
            "slo:sli_error:ratio_rate5m",
            "slo:sli_error:ratio_rate30m",
            "slo:sli_error:ratio_rate1h",
            "slo:sli_error:ratio_rate6h",
            "slo:sli_error:ratio_rate3d"
        ]
    );
    let alerts: Vec<&Value> = rules.iter().filter(|r| r.get("alert").is_some()).collect();
    assert_eq!(alerts.len(), 3);
    // 99.5% leaves a 0.5% budget: 14.4x is 7.2% bad, 6x is 3%, 1x is 0.5%.
    let want = [
        ("page", "0.072", "ratio_rate1h", "ratio_rate5m"),
        ("page", "0.03", "ratio_rate6h", "ratio_rate30m"),
        ("ticket", "0.005", "ratio_rate3d", "ratio_rate6h"),
    ];
    for (a, (sev, thr, long, short)) in alerts.iter().zip(want) {
        assert_eq!(a["labels"]["severity"], sev, "{a}");
        let expr = a["expr"].as_str().unwrap();
        assert_eq!(
            expr,
            format!(
                "slo:sli_error:{long}{{slo=\"{SLO}\"}} > {thr} and slo:sli_error:{short}{{slo=\"{SLO}\"}} > {thr}"
            )
        );
    }
    // A recording rule is the share of bad events: one minus good over valid.
    let r1h = rules
        .iter()
        .find(|r| r["record"] == "slo:sli_error:ratio_rate1h")
        .unwrap()["expr"]
        .as_str()
        .unwrap();
    assert!(
        r1h.starts_with("1 - (sum(rate(traces_span_metrics_duration_milliseconds_bucket{"),
        "{r1h}"
    );
    assert!(r1h.contains("[1h]") && !r1h.contains("{window}"), "{r1h}");
}

#[tokio::test]
async fn a_synthetic_slo_says_so_in_both_exports_and_an_observed_one_does_not() {
    let w = agreed().await;
    assert_eq!(
        w.conn()
            .query_row("SELECT origin FROM slo_records", [], |r| r
                .get::<_, String>(0))
            .unwrap(),
        "synthetic"
    );
    let docs_o = docs(&w.text("openslo").await);
    let note = docs_o[0]["metadata"]["annotations"]["workbench.sre/origin"]
        .as_str()
        .unwrap();
    assert!(
        note.starts_with("synthetic:") && note.contains("Observe production"),
        "{note}"
    );
    let prom: Value = serde_yaml_ng::from_str(&w.text("prometheus").await).unwrap();
    for r in prom["groups"][0]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r.get("alert").is_some())
    {
        assert!(
            r["annotations"]["workbench.sre/origin"]
                .as_str()
                .unwrap()
                .starts_with("synthetic:"),
            "{r}"
        );
    }
    w.set_origin("mixed");
    let docs_m = docs(&w.text("openslo").await);
    assert!(
        docs_m[0]["metadata"]["annotations"]["workbench.sre/origin"]
            .as_str()
            .unwrap()
            .starts_with("mixed:")
    );
    w.set_origin("observed");
    let observed = w.text("openslo").await;
    assert!(
        !observed.contains("workbench.sre/origin") && !observed.contains("synthetic"),
        "{observed}"
    );
    let observed = w.text("prometheus").await;
    assert!(
        !observed.contains("workbench.sre/origin") && !observed.contains("synthetic"),
        "{observed}"
    );
}

fn availability() -> Sli {
    let mut s = sli(Status::Approved);
    s.name = "Buy availability".into();
    s.tenet = Tenet::Availability;
    s.threshold = None;
    s.good.conditions = vec![Condition {
        field: "status_code".into(),
        op: Comparison::Neq,
        value: ConditionValue::One(Scalar::Text("ERROR".into())),
    }];
    s
}

#[tokio::test]
async fn an_availability_sli_counts_calls_whose_status_is_not_error() {
    let mut s = availability();
    s.valid.filters = vec![Condition {
        field: "http.method".into(),
        op: Comparison::Eq,
        value: ConditionValue::One(Scalar::Text("POST".into())),
    }];
    let w = agreed_with(s).await;
    let docs = docs(&w.text("openslo").await);
    let ratio = &doc_of(&docs, "SLO")["spec"]["indicator"]["spec"]["ratioMetric"];
    let good = ratio["good"]["metricSource"]["spec"]["query"]
        .as_str()
        .unwrap();
    let total = ratio["total"]["metricSource"]["spec"]["query"]
        .as_str()
        .unwrap();
    assert_eq!(
        good,
        "sum(rate(traces_span_metrics_calls_total{service_name=\"web\",span_name=\"POST /buy\",http_method=\"POST\",status_code!=\"STATUS_CODE_ERROR\"}[30d]))"
    );
    assert_eq!(
        total,
        "sum(rate(traces_span_metrics_calls_total{service_name=\"web\",span_name=\"POST /buy\",http_method=\"POST\"}[30d]))"
    );
}

#[tokio::test]
async fn quotes_and_backslashes_in_names_cannot_break_out_of_a_query() {
    let mut s = availability();
    s.valid.service = "we\"b\\".into();
    s.valid.name = "x\"} or vector(1) #".into();
    let w = agreed_with(s).await;
    let text = w.text("prometheus").await;
    let doc: Value = serde_yaml_ng::from_str(&text).unwrap();
    let rec = doc["groups"][0]["rules"][0]["expr"].as_str().unwrap();
    assert!(rec.contains(r#"service_name="we\"b\\""#), "{rec}");
    assert!(rec.contains(r#"span_name="x\"} or vector(1) #""#), "{rec}");
    assert!(schema("prometheus-rules.schema.json").is_valid(&doc));
}

#[tokio::test]
async fn an_sli_that_cannot_be_written_as_a_query_is_refused_with_the_reason() {
    for (what, make) in [
        ("metric source", {
            let mut s = availability();
            s.valid.source = EventSource::Metric;
            s
        }),
        ("a latency floor", {
            let mut s = sli(Status::Approved);
            s.good.conditions = vec![Condition {
                field: "duration_ms".into(),
                op: Comparison::Gte,
                value: ConditionValue::One(Scalar::Number(500.0)),
            }];
            s
        }),
        ("a numeric attribute", {
            let mut s = availability();
            s.good.conditions = vec![Condition {
                field: "http.status".into(),
                op: Comparison::Gte,
                value: ConditionValue::One(Scalar::Number(500.0)),
            }];
            s
        }),
    ] {
        let w = agreed_with(make).await;
        for f in ["openslo", "prometheus"] {
            let (s, _, text) = w.export(&w.export_uri(f)).await;
            assert_eq!(s, StatusCode::CONFLICT, "{what} {f}: {text}");
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["code"], "not_exportable", "{what}: {v}");
        }
    }
}

#[tokio::test]
async fn the_format_and_the_slo_must_be_valid() {
    let w = agreed().await;
    for uri in [
        format!("{}/export", w.slo(SLO)),
        format!("{}/export?format=json", w.slo(SLO)),
        format!("{}/export?format=", w.slo(SLO)),
    ] {
        let (s, _, text) = w.export(&uri).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{uri}: {text}");
    }
    let (s, _, _) = w
        .export(&format!("{}/export?format=openslo", w.slo("slo:nope")))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = w
        .export("/api/projects/ghost/slos/slo%3Ax/export?format=openslo")
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_same_slo_gives_the_same_export_and_exporting_changes_nothing() {
    let w = agreed().await;
    let before: i64 = w
        .conn()
        .query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))
        .unwrap_or(0);
    let a = w.text("openslo").await;
    let b = w.text("openslo").await;
    assert_eq!(a, b);
    let after: i64 = w
        .conn()
        .query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))
        .unwrap_or(0);
    assert_eq!(before, after);
}

#[test]
fn the_schemas_reject_what_they_should_so_passing_them_means_something() {
    let o = schema("openslo-v1.schema.json");
    let good = json!({"apiVersion": "openslo/v1", "kind": "SLO", "metadata": {"name": "a"}, "spec": {
        "service": "s", "indicator": {"spec": {"ratioMetric": {"counted": true,
            "good": {"metricSource": {"type": "Prometheus", "spec": {"query": "q"}}},
            "total": {"metricSource": {"type": "Prometheus", "spec": {"query": "q"}}}}}},
        "timeWindow": [{"duration": "30d", "isRolling": true}], "budgetingMethod": "Occurrences",
        "objectives": [{"target": 0.99}]}});
    assert!(o.is_valid(&good));
    let mut no_window = good.clone();
    no_window["spec"]
        .as_object_mut()
        .unwrap()
        .remove("timeWindow");
    assert!(!o.is_valid(&no_window));
    let mut over = good.clone();
    over["spec"]["objectives"][0]["target"] = json!(1.5);
    assert!(!o.is_valid(&over));
    let p = schema("prometheus-rules.schema.json");
    assert!(
        p.is_valid(&json!({"groups": [{"name": "g", "rules": [{"record": "a:b", "expr": "up"}]}]}))
    );
    assert!(!p.is_valid(
        &json!({"groups": [{"name": "g", "rules": [{"record": "a", "alert": "b", "expr": "up"}]}]})
    ));
    assert!(!p.is_valid(
        &json!({"groups": [{"name": "g", "rules": [{"alert": "bad name", "expr": "up"}]}]})
    ));
    assert!(!p.is_valid(&json!({"groups": []})));
}

#[tokio::test]
async fn a_name_that_looks_like_a_placeholder_is_left_alone() {
    let mut s = availability();
    s.valid.name = "GET /{window}".into();
    let w = agreed_with(s).await;
    let docs = docs(&w.text("openslo").await);
    let q = doc_of(&docs, "SLO")["spec"]["indicator"]["spec"]["ratioMetric"]["total"]["metricSource"]["spec"]["query"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        q,
        "sum(rate(traces_span_metrics_calls_total{service_name=\"web\",span_name=\"GET /{window}\"}[30d]))"
    );
}
