//! S4.2 (JavaScript): handlers, outbound calls, timeouts, retries and error handling, extracted with
//! tree-sitter from the demo's payment service and from small programs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use analysis::{Action, CallKind, Extraction, extract};

fn fixture(rel: &str) -> (String, String) {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/otel-demo/repo")
        .join(rel);
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| {
        panic!(
            "{}: {e}; run scripts/fetch-fixture.sh $(cat fixtures/otel-demo/COMMIT)",
            p.display()
        )
    });
    (rel.to_owned(), text)
}

fn js(src: &str) -> Extraction {
    extract("x.js", src).unwrap()
}

fn call<'a>(e: &'a Extraction, method: &str) -> &'a analysis::OutboundCall {
    e.calls
        .iter()
        .find(|c| c.method == method)
        .unwrap_or_else(|| {
            panic!(
                "no call `{method}`; found {:?}",
                e.calls.iter().map(|c| &c.method).collect::<Vec<_>>()
            )
        })
}

#[test]
fn the_payment_services_charge_handler_is_found() {
    let (file, text) = fixture("src/payment/index.js");
    let e = extract(&file, &text).unwrap();
    let h = e
        .handlers
        .iter()
        .find(|h| h.name == "charge")
        .expect("charge handler");
    assert_eq!(h.function, "chargeServiceHandler");
    let line = text.lines().nth(h.loc.line_start as usize - 1).unwrap();
    assert!(line.contains("function chargeServiceHandler"), "{line}");
    assert_eq!(h.symbol, "chargeServiceHandler");
}

#[test]
fn the_payment_services_own_code_makes_no_calls_of_a_kind_it_recognises() {
    // charge.js talks to the flag service through OpenFeature, a library this extractor does not
    // model: it must say nothing rather than guess.
    for rel in ["src/payment/index.js", "src/payment/charge.js"] {
        let (file, text) = fixture(rel);
        assert!(extract(&file, &text).unwrap().calls.is_empty(), "{rel}");
    }
}

#[test]
fn a_cited_symbol_really_is_on_the_cited_lines() {
    let (file, text) = fixture("src/payment/index.js");
    let e = extract(&file, &text).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    for h in &e.handlers {
        let span = lines[h.loc.line_start as usize - 1..h.loc.line_end as usize].join("\n");
        assert!(span.contains(&h.symbol), "{} not in {:?}", h.symbol, h.loc);
    }
}

#[test]
fn http_calls_name_the_verb_path_and_service() {
    let e = js(r#"
async function notify(order) {
  const res = await fetch(`${process.env.EMAIL_ADDR}/send`, { method: 'POST', body: order });
  return res;
}
async function rates() {
  return axios.get('http://rates:8080/rates', { timeout: 2500 });
}
"#);
    let n = call(&e, "POST /send");
    assert_eq!(
        (n.kind, n.target_hint.as_deref(), n.function.as_str()),
        (CallKind::Http, Some("email"), "notify")
    );
    let r = call(&e, "GET /rates");
    assert_eq!(r.client, "axios");
    assert_eq!(r.timeout.as_ref().unwrap().millis, Some(2500));
}

#[test]
fn timeouts_come_from_options_constants_and_abort_signals() {
    let e = js(r#"
const LIMIT = 4000;
async function a() { return axios.post('/a', {}, { timeout: LIMIT }); }
async function b() { return fetch('/b', { signal: AbortSignal.timeout(1500) }); }
async function c() { return fetch('/c'); }
"#);
    assert_eq!(
        call(&e, "POST /a").timeout.as_ref().unwrap().millis,
        Some(4000)
    );
    assert_eq!(
        call(&e, "GET /b").timeout.as_ref().unwrap().millis,
        Some(1500)
    );
    assert!(
        call(&e, "GET /c").timeout.is_none(),
        "no timeout found is not the same as a proven absence"
    );
}

#[test]
fn a_grpc_client_call_and_a_queue_publish_are_found() {
    let e = js(r#"
function pay(req, cb) {
  paymentClient.charge(req, (err, res) => cb(err, res));
}
async function emit(order) {
  await kafkaProducer.send({ topic: 'orders', messages: [order] });
}
"#);
    let g = call(&e, "charge");
    assert_eq!(
        (g.kind, g.target_hint.as_deref()),
        (CallKind::Grpc, Some("payment"))
    );
    let q = call(&e, "publish");
    assert_eq!(
        (q.kind, q.target_hint.as_deref()),
        (CallKind::Queue, Some("kafka"))
    );
}

fn chain(c: &analysis::OutboundCall) -> Vec<(&str, u8, Action)> {
    c.handling
        .iter()
        .map(|h| (h.function.as_str(), h.depth, h.action))
        .collect()
}

#[test]
fn what_a_catch_does_with_the_error_is_classified() {
    let e = js(r#"
async function rethrown() { try { await axios.get('/a'); } catch (err) { throw err; } }
async function logged() { try { await axios.get('/b'); } catch (err) { logger.warn({ err }); } }
async function swallowed() { try { await axios.get('/c'); } catch (err) { } }
async function viaCallback(call, callback) { try { await axios.get('/d'); } catch (err) { callback(err); } }
async function fatal() { try { await axios.get('/e'); } catch (err) { process.exit(1); } }
"#);
    let first = |m: &str| call(&e, m).handling.first().map(|h| h.action);
    assert_eq!(first("GET /a"), Some(Action::Returned));
    assert_eq!(first("GET /b"), Some(Action::LoggedOnly));
    assert_eq!(first("GET /c"), Some(Action::Ignored));
    assert_eq!(first("GET /d"), Some(Action::Returned));
    assert_eq!(first("GET /e"), Some(Action::Panics));
}

#[test]
fn an_awaited_call_nobody_catches_sends_the_error_up_and_a_dropped_one_is_ignored() {
    let e = js(r#"
async function up() { await axios.get('/up'); }
function dropped() { axios.get('/drop'); }
async function caught() { await axios.get('/p').catch(e => logger.error(e)); }
"#);
    assert_eq!(chain(call(&e, "GET /up")), [("up", 0, Action::Returned)]);
    assert_eq!(
        chain(call(&e, "GET /drop")),
        [("dropped", 0, Action::Ignored)]
    );
    assert_eq!(
        chain(call(&e, "GET /p")),
        [("caught", 0, Action::LoggedOnly)]
    );
}

#[test]
fn the_error_is_followed_up_through_callers_in_the_same_file() {
    let e = js(r#"
async function fetchRates() { return await axios.get('/rates'); }
async function price() { try { return await fetchRates(); } catch (e) { logger.warn(e); return 0; } }
"#);
    assert_eq!(
        chain(call(&e, "GET /rates")),
        [
            ("fetchRates", 0, Action::Returned),
            ("price", 1, Action::LoggedOnly)
        ]
    );
}

#[test]
fn retries_are_noticed_in_options_and_in_wrappers() {
    let e = js(r#"
async function a() { return axios.get('/a', { retries: 3 }); }
async function b() { return pRetry(() => axios.get('/b'), { retries: 5 }); }
async function c() { return axios.get('/c'); }
"#);
    assert_eq!(
        call(&e, "GET /a").retries.as_ref().unwrap().attempts,
        Some(3)
    );
    assert!(
        call(&e, "GET /b")
            .retries
            .as_ref()
            .unwrap()
            .setting
            .contains("pRetry")
    );
    assert!(call(&e, "GET /c").retries.is_none());
}

#[test]
fn express_routes_are_handlers() {
    let e = js(
        "const app = express();\napp.post('/pay', payHandler);\napp.get('/health', (req, res) => res.send('ok'));\nfunction payHandler(req, res) {}\n",
    );
    let names: Vec<(&str, &str)> = e
        .handlers
        .iter()
        .map(|h| (h.name.as_str(), h.function.as_str()))
        .collect();
    assert_eq!(
        names,
        [("POST /pay", "payHandler"), ("GET /health", "anonymous")]
    );
}

#[test]
fn broken_javascript_does_not_panic() {
    assert!(extract("x.js", "function ( {{{ ").unwrap().calls.is_empty());
}

#[test]
fn an_outbound_get_is_not_also_taken_for_an_inbound_route() {
    let e = js(
        "async function a() { return axios.get('/rates'); }\nfunction b() { return cache.get('/k'); }\nconst app = express();\napp.get('/real', realHandler);\nfunction realHandler() {}\n",
    );
    let names: Vec<&str> = e.handlers.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, ["GET /real"], "only the server's route is a handler");
    assert!(e.calls.iter().any(|c| c.method == "GET /rates"));
}

#[test]
fn a_call_in_a_nested_function_is_reported_once_under_that_function() {
    let e = js(
        "function outer() {\n  const inner = async () => { await fetch('/x'); };\n  return inner();\n}\n",
    );
    let calls: Vec<&str> = e
        .calls
        .iter()
        .filter(|c| c.method == "GET /x")
        .map(|c| c.function.as_str())
        .collect();
    assert_eq!(calls, ["inner"]);
}

#[test]
fn a_constant_in_one_function_never_gives_another_function_its_value() {
    let e = js(r#"
function a() { const t = 5000; return axios.get('/a', { timeout: t }); }
function b() { const t = 1; return axios.get('/b', { timeout: t }); }
const LIMIT = 700;
function c() { return axios.get('/c', { timeout: LIMIT }); }
function d() { const timeout = 900; return axios.get('/d', { timeout }); }
"#);
    assert_eq!(
        call(&e, "GET /a").timeout.as_ref().unwrap().millis,
        Some(5000)
    );
    assert_eq!(call(&e, "GET /b").timeout.as_ref().unwrap().millis, Some(1));
    assert_eq!(
        call(&e, "GET /c").timeout.as_ref().unwrap().millis,
        Some(700)
    );
    assert_eq!(
        call(&e, "GET /d").timeout.as_ref().unwrap().millis,
        Some(900),
        "`{{ timeout }}` shorthand is read"
    );
}

#[test]
fn a_catch_that_returns_a_default_is_swallowed_not_ignored() {
    let e = js(r#"
async function a() { try { return await axios.get('/a'); } catch (err) { return null; } }
async function b() { try { await axios.get('/b'); } catch (err) { } }
"#);
    let first = |m: &str| call(&e, m).handling.first().map(|h| h.action);
    assert_eq!(first("GET /a"), Some(Action::Defaulted));
    assert_eq!(first("GET /b"), Some(Action::Ignored));
}

#[test]
fn a_non_rpc_client_is_not_a_grpc_call() {
    let e = js(
        "async function a() { return redisClient.get('k'); }\nasync function b() { return dbClient.query('select 1'); }\n",
    );
    assert!(e.calls.is_empty(), "{:?}", e.calls);
}

#[test]
fn a_very_deeply_nested_file_does_not_overflow_the_stack() {
    let terms = "a+".repeat(80_000);
    let src = format!("var x = {terms}a;\nasync function f() {{ await axios.get('/x'); }}\n");
    let e = extract("x.js", &src).unwrap();
    assert_eq!(e.calls.len(), 1);
}

#[test]
fn a_file_with_thousands_of_functions_is_analysed_quickly() {
    let mut src = String::new();
    for i in 0..3000 {
        src.push_str(&format!("async function f{i}() {{ await axios.get('/m{i}'); }}\nasync function g{i}() {{ await f{i}(); }}\n"));
    }
    let started = std::time::Instant::now();
    let e = extract("x.js", &src).unwrap();
    assert_eq!(e.calls.len(), 3000);
    assert!(
        started.elapsed().as_secs() < 20,
        "took {:?}",
        started.elapsed()
    );
}

fn within(secs: u64, what: &str, f: impl FnOnce()) {
    let started = std::time::Instant::now();
    f();
    assert!(
        started.elapsed().as_secs() < secs,
        "{what} took {:?}",
        started.elapsed()
    );
}

#[test]
fn deep_nesting_around_an_actual_call_is_handled_quickly() {
    // A single call under 20,000 parentheses, and calls nested in calls: the work around each call
    // (finding its statement, its try, its catch) must not depend on how deep it sits.
    let open = "(".repeat(20_000);
    let close = ")".repeat(20_000);
    let one = format!(
        "async function f() {{ try {{ await {open}fetch('/x'){close}; }} catch (e) {{ throw e; }} }}\n"
    );
    within(20, "one call under 20,000 parentheses", || {
        let e = js(&one);
        assert_eq!(e.calls.len(), 1);
        assert_eq!(e.calls[0].handling[0].action, Action::Returned);
    });
    let nested = format!(
        "async function f() {{ await {}fetch('/x'){}; }}\n",
        "fetch(".repeat(3000),
        ")".repeat(3000)
    );
    within(20, "calls nested 3,000 deep", || {
        let e = js(&nested);
        assert!(!e.calls.is_empty());
    });
}

#[test]
fn deep_nesting_inside_a_timeout_value_does_not_overflow_the_stack() {
    let open = "(".repeat(100_000);
    let close = ")".repeat(100_000);
    let src =
        format!("async function f() {{ return fetch('/x', {{ timeout: {open}5{close} }}); }}\n");
    within(30, "parenthesised timeout", || {
        let e = js(&src);
        assert_eq!(e.calls.len(), 1);
    });
    let consts: String = (0..3000)
        .map(|i| format!("const c{i} = c{};\n", i + 1))
        .collect();
    let chain = format!(
        "{consts}const c3000 = 7;\nasync function g() {{ return fetch('/y', {{ timeout: c0 }}); }}\n"
    );
    within(30, "a chain of 3,000 constants", || {
        let e = js(&chain);
        assert_eq!(e.calls.len(), 1);
    });
}
