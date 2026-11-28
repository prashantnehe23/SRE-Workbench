//! S4.2 (Go): handlers, outbound calls, timeouts, retries and error handling, extracted with
//! tree-sitter from the demo's checkout service and from small programs.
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

fn checkout() -> (Extraction, String) {
    let (file, text) = fixture("src/checkout/main.go");
    (extract(&file, &text).unwrap(), text)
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

fn go(src: &str) -> Extraction {
    extract("x.go", src).unwrap()
}

#[test]
fn the_checkout_services_inbound_handler_is_found() {
    let (e, text) = checkout();
    let names: Vec<&str> = e.handlers.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(
        names,
        ["PlaceOrder"],
        "health Check/Watch are not business handlers"
    );
    let h = &e.handlers[0];
    assert_eq!(h.function, "PlaceOrder");
    let line = text.lines().nth(h.loc.line_start as usize - 1).unwrap();
    assert!(line.contains("func (cs *checkout) PlaceOrder"), "{line}");
}

#[test]
fn the_call_to_payment_is_found_with_its_location() {
    let (e, text) = checkout();
    let c = call(&e, "Charge");
    assert_eq!(
        (c.kind, c.function.as_str(), c.target_hint.as_deref()),
        (CallKind::Grpc, "chargeCard", Some("payment"))
    );
    assert_eq!(c.symbol, "paymentService.Charge");
    let line = text.lines().nth(c.loc.line_start as usize - 1).unwrap();
    assert!(line.contains("paymentService.Charge("), "{line}");
}

#[test]
fn the_other_grpc_calls_name_the_service_they_call() {
    let (e, _) = checkout();
    for (method, hint) in [
        ("GetCart", "cart"),
        ("EmptyCart", "cart"),
        ("Convert", "currency"),
        ("GetProduct", "product-catalog"),
    ] {
        let c = call(&e, method);
        assert_eq!(
            (c.kind, c.target_hint.as_deref()),
            (CallKind::Grpc, Some(hint)),
            "{method}"
        );
    }
}

#[test]
fn http_calls_are_found_at_the_send_with_the_verb_path_and_service() {
    let (e, _) = checkout();
    let mail = call(&e, "POST /send_order_confirmation");
    assert_eq!(
        (
            mail.kind,
            mail.function.as_str(),
            mail.target_hint.as_deref()
        ),
        (CallKind::Http, "sendOrderConfirmation", Some("email"))
    );
    assert!(mail.symbol.ends_with(".Do"), "{}", mail.symbol);
    assert_eq!(
        call(&e, "POST /ship-order").target_hint.as_deref(),
        Some("shipping")
    );
    assert_eq!(
        call(&e, "POST /get-quote").target_hint.as_deref(),
        Some("shipping")
    );
}

#[test]
fn a_timeout_is_tied_to_the_call_that_uses_its_context() {
    let (e, _) = checkout();
    // The email call runs under `context.WithTimeout(ctx, emailRequestTimeout)` with a one second constant.
    let t = call(&e, "POST /send_order_confirmation")
        .timeout
        .as_ref()
        .expect("email timeout");
    assert_eq!(t.millis, Some(1000));
    assert_eq!(t.expr, "emailRequestTimeout");
    // The payment call has no timeout of its own: none is found in its function.
    assert!(call(&e, "Charge").timeout.is_none());
    assert!(call(&e, "POST /ship-order").timeout.is_none());
}

#[test]
fn the_queue_publish_is_found() {
    let (e, _) = checkout();
    let q = call(&e, "publish");
    assert_eq!(
        (q.kind, q.function.as_str(), q.target_hint.as_deref()),
        (CallKind::Queue, "sendToPostProcessor", Some("kafka"))
    );
}

fn chain(c: &analysis::OutboundCall) -> Vec<(&str, u8, Action)> {
    c.handling
        .iter()
        .map(|h| (h.function.as_str(), h.depth, h.action))
        .collect()
}

#[test]
fn what_happens_to_each_calls_error_is_followed_up_through_its_callers() {
    let (e, _) = checkout();
    // Charge: returned by chargeCard, then returned by PlaceOrder to the shopper.
    assert_eq!(
        chain(call(&e, "Charge")),
        [
            ("chargeCard", 0, Action::Returned),
            ("PlaceOrder", 1, Action::Returned)
        ]
    );
    // EmptyCart: returned by emptyUserCart, then dropped by PlaceOrder (`_ = cs.emptyUserCart(...)`).
    assert_eq!(
        chain(call(&e, "EmptyCart")),
        [
            ("emptyUserCart", 0, Action::Returned),
            ("PlaceOrder", 1, Action::Ignored)
        ]
    );
    // The confirmation email: returned by sendOrderConfirmation, then only logged by PlaceOrder.
    assert_eq!(
        chain(call(&e, "POST /send_order_confirmation")),
        [
            ("sendOrderConfirmation", 0, Action::Returned),
            ("PlaceOrder", 1, Action::LoggedOnly)
        ]
    );
    // The Kafka publish: its errors arrive on a channel and are only recorded and logged.
    assert_eq!(
        chain(call(&e, "publish")),
        [("sendToPostProcessor", 0, Action::LoggedOnly)]
    );
}

#[test]
fn every_citation_is_text_that_really_is_on_the_cited_lines() {
    // The validator (S2.9) checks each symbol against its lines at the commit, so none may be invented.
    let (e, text) = checkout();
    let lines: Vec<&str> = text.lines().collect();
    let cited = |loc: &analysis::Loc, symbol: &str| {
        assert!(
            loc.line_start >= 1
                && loc.line_end as usize <= lines.len()
                && loc.line_start <= loc.line_end,
            "{loc:?}"
        );
        let span = lines[loc.line_start as usize - 1..loc.line_end as usize].join("\n");
        assert!(
            span.contains(symbol),
            "`{symbol}` is not in lines {}-{}",
            loc.line_start,
            loc.line_end
        );
    };
    for h in &e.handlers {
        cited(&h.loc, &h.symbol);
    }
    for c in &e.calls {
        cited(&c.loc, &c.symbol);
        if let Some(t) = &c.timeout {
            cited(&t.loc, &t.symbol);
        }
        for h in &c.handling {
            cited(&h.loc, &h.symbol);
        }
    }
    assert!(e.calls.len() >= 10);
}

#[test]
fn durations_are_worked_out_from_constants_and_arithmetic() {
    let src = r#"package p
import ("context"; "net/http"; "time")
const base = 2 * time.Second
const slow = base * 3
func a(ctx context.Context, c *C) error {
	t, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	_, err := c.cli.Go(t, &pb.GoRequest{})
	return err
}
func b(ctx context.Context, c *C) error {
	t, cancel := context.WithTimeout(ctx, time.Duration(30)*time.Second)
	defer cancel()
	_, err := c.cli.Go(t, &pb.GoRequest{})
	return err
}
func d(ctx context.Context, c *C) error {
	t, cancel := context.WithTimeout(ctx, slow)
	defer cancel()
	_, err := c.cli.Go(t, &pb.GoRequest{})
	return err
}
func e(ctx context.Context, c *C, n int) error {
	t, cancel := context.WithTimeout(ctx, time.Duration(n)*time.Millisecond)
	defer cancel()
	_, err := c.cli.Go(t, &pb.GoRequest{})
	return err
}
func f(ctx context.Context, c *C) error {
	t, cancel := context.WithTimeout(ctx, 250*time.Millisecond)
	defer cancel()
	_, err := c.cli.Go(t, &pb.GoRequest{})
	return err
}
var _ = http.StatusOK
"#;
    let e = go(src);
    let ms: Vec<(String, Option<u64>)> = e
        .calls
        .iter()
        .map(|c| (c.function.clone(), c.timeout.as_ref().unwrap().millis))
        .collect();
    assert_eq!(
        ms,
        [
            ("a".into(), Some(5000)),
            ("b".into(), Some(30_000)),
            ("d".into(), Some(6000)),
            ("e".into(), None),
            ("f".into(), Some(250))
        ],
        "an expression that cannot be worked out has no value, but is still reported"
    );
}

#[test]
fn error_handling_is_classified() {
    let src = r#"package p
func ignored(ctx context.Context, c *C) {
	_, _ = c.cli.A(ctx, &pb.ARequest{})
}
func discarded(ctx context.Context, c *C) {
	c.cli.B(ctx, &pb.BRequest{})
}
func unchecked(ctx context.Context, c *C) {
	r, err := c.cli.C(ctx, &pb.CRequest{})
	use(r, err)
}
func logged(ctx context.Context, c *C) {
	if _, err := c.cli.D(ctx, &pb.DRequest{}); err != nil {
		logger.Warn("failed")
	}
}
func fatal(ctx context.Context, c *C) {
	if _, err := c.cli.E(ctx, &pb.ERequest{}); err != nil {
		log.Fatal(err)
	}
}
func returned(ctx context.Context, c *C) error {
	_, err := c.cli.F(ctx, &pb.FRequest{})
	if err != nil {
		return fmt.Errorf("f: %w", err)
	}
	return nil
}
func swallowed(ctx context.Context, c *C) error {
	_, err := c.cli.G(ctx, &pb.GRequest{})
	if err != nil {
		return nil
	}
	return nil
}
"#;
    let e = go(src);
    let action = |m: &str| call(&e, m).handling.first().map(|h| h.action);
    assert_eq!(action("A"), Some(Action::Ignored));
    assert_eq!(action("B"), Some(Action::Ignored));
    assert_eq!(
        action("C"),
        Some(Action::Ignored),
        "an error that is never checked"
    );
    assert_eq!(action("D"), Some(Action::LoggedOnly));
    assert_eq!(action("E"), Some(Action::Panics));
    assert_eq!(action("F"), Some(Action::Returned));
    // `return nil` in an error branch drops the error even though it returns: swallowed, which is
    // different from never looking at it.
    assert_eq!(action("G"), Some(Action::Defaulted));
}

#[test]
fn retries_in_the_function_are_noticed() {
    let src = r#"package p
func a(ctx context.Context, c *C) error {
	return retry.Do(3, func() error {
		_, err := c.cli.A(ctx, &pb.ARequest{})
		return err
	})
}
func b(ctx context.Context, c *C) error {
	_, err := c.cli.B(ctx, &pb.BRequest{})
	return err
}
"#;
    let e = go(src);
    let r = call(&e, "A").retries.as_ref().expect("retry");
    assert_eq!(r.attempts, Some(3));
    assert!(r.setting.contains("retry.Do"));
    assert!(call(&e, "B").retries.is_none());
}

#[test]
fn http_calls_sent_in_one_step_and_net_http_handlers_are_found() {
    let src = r#"package p
func fetch(c *C) error {
	_, err := http.Get(c.ratesAddr + "/rates")
	return err
}
func main() {
	http.HandleFunc("/health", healthHandler)
}
func healthHandler(w http.ResponseWriter, r *http.Request) {}
"#;
    let e = go(src);
    let c = call(&e, "GET /rates");
    assert_eq!(
        (c.kind, c.target_hint.as_deref()),
        (CallKind::Http, Some("rates"))
    );
    assert_eq!(
        (e.handlers[0].name.as_str(), e.handlers[0].function.as_str()),
        ("/health", "healthHandler")
    );
}

#[test]
fn a_call_that_is_part_of_a_bigger_expression_gets_no_handling_rather_than_a_guess() {
    let src =
        "package p\nfunc a(ctx context.Context, c *C) {\n\tlog(c.cli.A(ctx, &pb.ARequest{}))\n}\n";
    let e = go(src);
    assert!(call(&e, "A").handling.is_empty());
}

#[test]
fn recursion_between_functions_does_not_loop() {
    let src = r#"package p
func a(ctx context.Context, c *C) error {
	_, err := c.cli.A(ctx, &pb.ARequest{})
	if err != nil {
		return b(ctx, c)
	}
	return nil
}
func b(ctx context.Context, c *C) error {
	err := a(ctx, c)
	if err != nil {
		return err
	}
	return nil
}
"#;
    let e = go(src);
    assert!(call(&e, "A").handling.len() <= 8);
}

#[test]
fn a_file_that_is_not_go_or_javascript_is_refused_and_broken_go_does_not_panic() {
    assert!(extract("x.py", "print(1)").is_err());
    let e = extract("x.go", "package p\nfunc broken( {{{").unwrap();
    assert!(e.calls.is_empty());
}

#[test]
fn an_error_returned_without_an_if_is_still_returned() {
    let e = go(r#"package p
func a(ctx context.Context, c *C) error {
	_, err := c.cli.A(ctx, &pb.ARequest{})
	return err
}
func b(ctx context.Context, c *C) (int, error) {
	r, err := c.cli.B(ctx, &pb.BRequest{})
	return r.N, err
}
func d(ctx context.Context, c *C) error {
	_, err := c.cli.D(ctx, &pb.DRequest{})
	if err == nil {
		return nil
	} else {
		return fmt.Errorf("d: %w", err)
	}
}
func f(ctx context.Context, c *C) {
	_, err := c.cli.F(ctx, &pb.FRequest{})
	if err == nil {
		logger.Info("ok")
	} else {
		logger.Warn("failed")
	}
}
"#);
    let first = |m: &str| call(&e, m).handling.first().map(|h| h.action);
    assert_eq!(first("A"), Some(Action::Returned));
    assert_eq!(first("B"), Some(Action::Returned));
    assert_eq!(
        first("D"),
        Some(Action::Returned),
        "the else of `err == nil` handles the error"
    );
    assert_eq!(first("F"), Some(Action::LoggedOnly));
}

#[test]
fn a_reused_err_is_not_credited_to_the_wrong_call() {
    let e = go(r#"package p
func a(ctx context.Context, c *C) error {
	_, err := c.cli.First(ctx, &pb.FirstRequest{})
	_, err = c.cli.Second(ctx, &pb.SecondRequest{})
	if err != nil {
		return err
	}
	return nil
}
"#);
    let first = |m: &str| call(&e, m).handling.first().map(|h| h.action);
    assert_eq!(
        first("First"),
        Some(Action::Ignored),
        "its error was overwritten before anything looked at it"
    );
    assert_eq!(first("Second"), Some(Action::Returned));
}

#[test]
fn a_duration_that_overflows_is_not_a_value_and_does_not_panic() {
    let e = go(r#"package p
func a(ctx context.Context, c *C) error {
	t, cancel := context.WithTimeout(ctx, 99999999999999*time.Hour)
	defer cancel()
	_, err := c.cli.A(ctx, &pb.ARequest{})
	_ = t
	return err
}
func b(ctx context.Context, c *C) error {
	t, cancel := context.WithTimeout(ctx, 99999999999999*time.Hour)
	defer cancel()
	_, err := c.cli.B(t, &pb.BRequest{})
	return err
}
"#);
    assert_eq!(call(&e, "B").timeout.as_ref().unwrap().millis, None);
}

#[test]
fn a_constant_inside_one_function_never_gives_another_function_its_value() {
    let e = go(r#"package p
func a(ctx context.Context, c *C) error {
	const limit = 5 * time.Second
	t, cancel := context.WithTimeout(ctx, limit)
	defer cancel()
	_, err := c.cli.A(t, &pb.ARequest{})
	return err
}
func b(ctx context.Context, c *C) error {
	const limit = 1 * time.Millisecond
	t, cancel := context.WithTimeout(ctx, limit)
	defer cancel()
	_, err := c.cli.B(t, &pb.BRequest{})
	return err
}
"#);
    // Function-level constants are not tracked at all, so neither is given a (possibly wrong) value.
    assert_eq!(call(&e, "A").timeout.as_ref().unwrap().millis, None);
    assert_eq!(call(&e, "B").timeout.as_ref().unwrap().millis, None);
}

#[test]
fn a_very_deeply_nested_file_does_not_overflow_the_stack() {
    let terms = "a+".repeat(60_000);
    let src = format!(
        "package p\nvar x = {terms}a\nfunc f(ctx context.Context, c *C) error {{\n\t_, err := c.cli.A(ctx, &pb.ARequest{{}})\n\treturn err\n}}\n"
    );
    let e = extract("x.go", &src).unwrap();
    assert_eq!(e.calls.len(), 1);
}

#[test]
fn a_file_with_thousands_of_functions_is_analysed_quickly() {
    let mut src = String::from("package p\n");
    for i in 0..3000 {
        src.push_str(&format!("func f{i}(ctx context.Context, c *C) error {{\n\t_, err := c.cli.M{i}(ctx, &pb.M{i}Request{{}})\n\treturn err\n}}\n"));
    }
    let started = std::time::Instant::now();
    let e = extract("x.go", &src).unwrap();
    assert_eq!(e.calls.len(), 3000);
    assert!(
        started.elapsed().as_secs() < 20,
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn a_local_that_shadows_a_package_constant_is_not_given_the_constants_value() {
    let e = go(r#"package p
const timeout = 5 * time.Second
func uses(ctx context.Context, c *C) error {
	t, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	_, err := c.cli.Uses(t, &pb.UsesRequest{})
	return err
}
func shadows(ctx context.Context, c *C) error {
	timeout := 1 * time.Second
	t, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	_, err := c.cli.Shadows(t, &pb.ShadowsRequest{})
	return err
}
func param(ctx context.Context, c *C, timeout time.Duration) error {
	t, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	_, err := c.cli.Param(t, &pb.ParamRequest{})
	return err
}
"#);
    assert_eq!(
        call(&e, "Uses").timeout.as_ref().unwrap().millis,
        Some(5000)
    );
    assert_eq!(
        call(&e, "Shadows").timeout.as_ref().unwrap().millis,
        None,
        "the local is not the package constant"
    );
    assert_eq!(
        call(&e, "Param").timeout.as_ref().unwrap().millis,
        None,
        "a parameter is not either"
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
fn deep_nesting_inside_a_duration_does_not_overflow_the_stack() {
    let open = "(".repeat(100_000);
    let close = ")".repeat(100_000);
    let paren = format!(
        "package p\nfunc f(ctx context.Context, c *C) error {{\n\tt, cancel := context.WithTimeout(ctx, {open}5{close}*time.Second)\n\tdefer cancel()\n\t_, err := c.cli.A(t, &pb.ARequest{{}})\n\treturn err\n}}\n"
    );
    within(30, "parenthesised duration", || {
        let e = go(&paren);
        assert_eq!(e.calls.len(), 1);
    });
    let dur = "time.Duration(".repeat(50_000) + "5" + &")".repeat(50_000);
    let nested = format!(
        "package p\nfunc f(ctx context.Context, c *C) error {{\n\tt, cancel := context.WithTimeout(ctx, {dur}*time.Second)\n\tdefer cancel()\n\t_, err := c.cli.A(t, &pb.ARequest{{}})\n\treturn err\n}}\n"
    );
    within(30, "nested time.Duration", || {
        let e = go(&nested);
        assert_eq!(e.calls.len(), 1);
    });
}

#[test]
fn a_return_buried_in_deeply_nested_blocks_is_found_quickly() {
    let n = 12_000;
    let open = "if x {\n".repeat(n);
    let close = "}\n".repeat(n);
    let src = format!(
        "package p\nfunc f(ctx context.Context, c *C) error {{\n\t_, err := c.cli.A(ctx, &pb.ARequest{{}})\n\tif err != nil {{\n{open}return err\n{close}\t}}\n\treturn nil\n}}\n"
    );
    within(20, "return under nested ifs", || {
        let e = go(&src);
        assert_eq!(e.calls.len(), 1);
        assert_eq!(e.calls[0].handling[0].action, Action::Returned);
    });
}

#[test]
fn a_call_nested_inside_thousands_of_calls_is_handled_quickly() {
    let n = 3000;
    let src = format!(
        "package p\nfunc f(ctx context.Context, c *C) error {{\n\t_, err := {}c.cli.A(ctx, &pb.ARequest{{}}){}\n\treturn err\n}}\n",
        "wrap(".repeat(n),
        ")".repeat(n)
    );
    within(20, "nested calls", || {
        let _ = go(&src);
    });
}
