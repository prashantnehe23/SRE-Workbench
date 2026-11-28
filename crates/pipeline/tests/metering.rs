//! S2.6: every model call is recorded (R14); a per-run cost cap stops a stage before the next call
//! and the stage resumes after the cap is raised; prices are configuration.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use llm::config::ProviderId;
use llm::meter::Metered;
use llm::price::{PriceError, PriceTable};
use llm::provider::{ChatRequest, ChatResponse, OutputSchema, Provider, ProviderError, Usage};
use llm::structured::{ValidityTally, run_structured};
use pipeline::stage::{StageEngine, StageStatus};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use sre_core::Stage;
use sre_core::redact::Redactor;
use tempfile::TempDir;

const RUN: &str = "run1";
const STAGE: Stage = Stage::Fmea;
const MODEL: &str = "gpt-4o-mini";

struct Scripted {
    answers: Mutex<Vec<Result<(String, Usage), ProviderError>>>,
    calls: Mutex<u32>,
}

impl Scripted {
    fn new(answers: Vec<Result<(String, Usage), ProviderError>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            calls: Mutex::new(0),
        })
    }
    fn calls(&self) -> u32 {
        *self.calls.lock().unwrap()
    }
}

impl Provider for Scripted {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        *self.calls.lock().unwrap() += 1;
        let (text, usage) = self.answers.lock().unwrap().remove(0)?;
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&text),
            usage,
        })
    }
}

fn usage(i: u64, o: u64) -> Usage {
    Usage {
        input_tokens: i,
        output_tokens: o,
    }
}

fn ok(text: &str, i: u64, o: u64) -> Result<(String, Usage), ProviderError> {
    Ok((text.to_owned(), usage(i, o)))
}

fn request(model: &str) -> ChatRequest {
    let r = Redactor::standard();
    ChatRequest::new(model, r.redact_text("sys"), r.redact_text("user"))
}

struct World {
    dir: TempDir,
    engine: Arc<StageEngine>,
}

fn world() -> World {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("w.db");
    let backup = dir.path().join("b");
    let conn = open_with(
        &StoreFiles {
            db: &db,
            graph: None,
            backup_dir: &backup,
        },
        MIGRATIONS,
        "20261128T000000Z",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('p1','demo',1)",
        [],
    )
    .unwrap();
    let graph = Arc::new(graph::sqlite::SqliteGraph::open(&dir.path().join("g.sqlite")).unwrap());
    let engine = Arc::new(StageEngine::new(conn, graph));
    engine.create_run(RUN, "p1", "j1", 1).unwrap();
    engine.create_run("run2", "p1", "j1", 1).unwrap();
    World { dir, engine }
}

impl World {
    fn metered(&self, p: Arc<Scripted>, run: &str) -> Metered {
        Metered::new(
            p,
            PriceTable::bundled().unwrap(),
            self.engine.clone(),
            run,
            STAGE,
        )
        .with_clock(|| 1_700_000_000_000)
    }
    fn sql(&self) -> Connection {
        Connection::open(self.dir.path().join("w.db")).unwrap()
    }
}

#[test]
fn every_call_writes_a_row_with_all_the_r14_fields() {
    let w = world();
    let p = Scripted::new(vec![ok("a", 1_000_000, 500_000)]);
    w.metered(p, RUN).chat(&request(MODEL)).unwrap();
    let row: (String, String, String, String, i64, i64, i64, f64, String, i64) = w
        .sql()
        .query_row(
            "SELECT run_id, stage, provider, model, input_tokens, output_tokens, latency_ms, cost_usd, outcome, created_at FROM llm_calls",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
        )
        .unwrap();
    assert_eq!(
        (
            row.0.as_str(),
            row.1.as_str(),
            row.2.as_str(),
            row.3.as_str()
        ),
        (RUN, "fmea", "openai", MODEL)
    );
    assert_eq!((row.4, row.5), (1_000_000, 500_000));
    assert!(row.6 >= 0);
    // 1M input at 0.15 + 0.5M output at 0.60 = 0.45
    assert!((row.7 - 0.45).abs() < 1e-9, "{}", row.7);
    assert_eq!((row.8.as_str(), row.9), ("answered", 1_700_000_000_000));
    assert!((w.engine.spent(RUN).unwrap() - 0.45).abs() < 1e-9);
}

#[test]
fn a_failed_call_is_recorded_too_with_its_outcome() {
    let w = world();
    let p = Scripted::new(vec![Err(ProviderError::Timeout)]);
    assert!(w.metered(p, RUN).chat(&request(MODEL)).is_err());
    let (outcome, cost, tokens): (String, f64, i64) = w
        .sql()
        .query_row(
            "SELECT outcome, cost_usd, input_tokens FROM llm_calls",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((outcome.as_str(), cost, tokens), ("timeout", 0.0, 0));
}

#[test]
fn prices_are_configuration_not_code() {
    let t = PriceTable::from_json(r#"{"models":{"openai/custom":{"input":10.0,"output":20.0}}}"#)
        .unwrap();
    let cost = t
        .cost(ProviderId::OpenAi, "custom", usage(100_000, 50_000))
        .unwrap();
    assert!((cost - 2.0).abs() < 1e-9);
    // The bundled file prices every model the project names by default.
    let b = PriceTable::bundled().unwrap();
    for (p, m) in [
        (ProviderId::OpenAi, "gpt-4o"),
        (ProviderId::Mistral, "mistral-large-latest"),
    ] {
        assert!(b.price(p, m).is_ok(), "{m}");
    }
    assert!(matches!(
        t.price(ProviderId::Mistral, "custom"),
        Err(PriceError::Unknown { .. })
    ));
    for bad in [
        "{}",
        r#"{"models":{"openai/x":{"input":-1,"output":1}}}"#,
        "nope",
    ] {
        assert!(PriceTable::from_json(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_model_with_no_price_is_refused_before_any_call() {
    let w = world();
    let p = Scripted::new(vec![ok("a", 1, 1)]);
    let err = w
        .metered(p.clone(), RUN)
        .chat(&request("mystery-model"))
        .unwrap_err();
    assert!(matches!(err, ProviderError::UnknownPrice(_)), "{err:?}");
    assert_eq!(p.calls(), 0);
}

#[test]
fn the_default_cap_is_five_dollars() {
    let w = world();
    assert_eq!(w.engine.cost_cap(RUN).unwrap(), 5.0);
}

#[test]
fn the_cap_is_checked_before_each_call_and_the_stage_halts_with_cost_cap() {
    let w = world();
    w.engine.start(RUN, STAGE, 2).unwrap();
    // 10M output tokens at 0.60 = 6.00 USD: the first call alone passes the 5 USD cap.
    let p = Scripted::new(vec![ok("a", 0, 10_000_000), ok("b", 1, 1)]);
    let m = w.metered(p.clone(), RUN);
    m.chat(&request(MODEL)).unwrap();
    let err = m.chat(&request(MODEL)).unwrap_err();
    assert!(matches!(err, ProviderError::CostCap { .. }), "{err:?}");
    assert_eq!(p.calls(), 1, "the second call was never made");
    // The stage fails with the reason `cost_cap`.
    let schema = OutputSchema::new("a", serde_json::json!({"type": "object"}));
    let failure = run_structured(
        &m,
        &Redactor::standard(),
        STAGE,
        request(MODEL),
        &schema,
        &ValidityTally::default(),
    )
    .unwrap_err();
    assert_eq!(failure.reason(), "cost_cap");
    w.engine.fail(RUN, STAGE, &failure.reason(), 3).unwrap();
    let state = w.engine.status(RUN, STAGE).unwrap();
    assert_eq!(state.status, StageStatus::Failed);
    assert_eq!(state.failure_reason.as_deref(), Some("cost_cap"));
}

#[test]
fn the_stage_resumes_after_the_cap_is_raised() {
    let w = world();
    w.engine.start(RUN, STAGE, 2).unwrap();
    let p = Scripted::new(vec![ok("{}", 0, 10_000_000), ok("{}", 1, 1)]);
    let m = w.metered(p.clone(), RUN);
    m.chat(&request(MODEL)).unwrap();
    assert!(matches!(
        m.chat(&request(MODEL)),
        Err(ProviderError::CostCap { .. })
    ));
    w.engine.fail(RUN, STAGE, "cost_cap", 3).unwrap();

    // The cap can only be raised, and the change is audited.
    assert!(w.engine.raise_cost_cap(RUN, 5.0, "pat", 4).is_err());
    assert!(w.engine.raise_cost_cap(RUN, 4.0, "pat", 4).is_err());
    w.engine.raise_cost_cap(RUN, 20.0, "pat", 4).unwrap();
    assert_eq!(w.engine.cost_cap(RUN).unwrap(), 20.0);
    let audited: i64 = w
        .sql()
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE action = 'raise_cost_cap' AND actor = 'pat'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(audited, 1);

    w.engine.start(RUN, STAGE, 5).unwrap(); // failed -> running: resume
    m.chat(&request(MODEL)).unwrap();
    assert_eq!(p.calls(), 2);
}

#[test]
fn the_cap_is_per_run() {
    let w = world();
    let p = Scripted::new(vec![ok("a", 0, 10_000_000), ok("b", 1, 1)]);
    w.metered(p.clone(), RUN).chat(&request(MODEL)).unwrap();
    // run1 is over its cap and is refused without a call; run2 has spent nothing.
    let err = w.metered(p.clone(), RUN).chat(&request(MODEL)).unwrap_err();
    assert!(matches!(err, ProviderError::CostCap { .. }), "{err:?}");
    assert_eq!(p.calls(), 1);
    let other = w.metered(Scripted::new(vec![ok("c", 1, 1)]), "run2");
    other.chat(&request(MODEL)).unwrap();
}

#[test]
fn a_call_for_an_unknown_run_is_not_made_silently() {
    let w = world();
    let p = Scripted::new(vec![ok("a", 1, 1)]);
    let err = w
        .metered(p.clone(), "no-such-run")
        .chat(&request(MODEL))
        .unwrap_err();
    assert!(matches!(err, ProviderError::Metering(_)), "{err:?}");
    assert_eq!(p.calls(), 0);
}

#[test]
fn schema_validity_is_recorded_per_stage_in_the_database() {
    let w = world();
    let schema = OutputSchema::new(
        "a",
        serde_json::json!({"type":"object","required":["x"],"properties":{"x":{"type":"integer"}}}),
    );
    let tally = ValidityTally::default();
    let run = |stage: Stage, answers: Vec<Result<(String, Usage), ProviderError>>| {
        let m = Metered::new(
            Scripted::new(answers),
            PriceTable::bundled().unwrap(),
            w.engine.clone(),
            RUN,
            stage,
        );
        let _ = run_structured(
            &m,
            &Redactor::standard(),
            stage,
            request(MODEL),
            &schema,
            &tally,
        );
    };
    run(Stage::Fmea, vec![ok(r#"{"x":1}"#, 1, 1)]);
    run(Stage::Fmea, vec![ok(r#"{"x":2}"#, 1, 1)]);
    run(Stage::Fmea, vec![ok("{}", 1, 1), ok(r#"{"x":3}"#, 1, 1)]); // invalid, then repaired
    run(Stage::Fmea, vec![ok("{}", 1, 1), ok("{}", 1, 1)]); // invalid twice
    run(Stage::Sli, vec![ok(r#"{"x":1}"#, 1, 1)]);
    // fmea: 2 of 4 first calls valid; sli: 1 of 1; code: none.
    assert_eq!(
        w.engine.schema_validity_rate(Stage::Fmea).unwrap(),
        Some(0.5)
    );
    assert_eq!(
        w.engine.schema_validity_rate(Stage::Sli).unwrap(),
        Some(1.0)
    );
    assert_eq!(w.engine.schema_validity_rate(Stage::Code).unwrap(), None);
    // A plain call outside run_structured is `answered` and does not count towards the rate.
    let m = Metered::new(
        Scripted::new(vec![ok("x", 1, 1)]),
        PriceTable::bundled().unwrap(),
        w.engine.clone(),
        RUN,
        Stage::Code,
    );
    m.chat(&request(MODEL)).unwrap();
    assert_eq!(w.engine.schema_validity_rate(Stage::Code).unwrap(), None);
    let outcomes: Vec<String> = {
        let c = w.sql();
        let mut st = c
            .prepare("SELECT outcome FROM llm_calls WHERE stage='fmea' ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(
        outcomes,
        [
            "ok",
            "ok",
            "schema_invalid",
            "repair_ok",
            "schema_invalid",
            "repair_invalid"
        ]
    );
}
