//! Structural extraction for Go (S4.2, R3): handlers, outbound calls, timeouts, retries and what is
//! done with the errors of outbound calls. Parsed with tree-sitter; no model is involved.
//!
//! What it recognises, and so what it cannot see:
//! * **Handlers:** methods `(ctx context.Context, req *pkg.XRequest) (...)` (a gRPC server method,
//!   health checks excepted) and `http.HandleFunc`/`Handle` registrations.
//! * **Outbound calls:** `x.Method(ctx, &pkg.MethodRequest{...})` (a gRPC client call, recognised by
//!   its request type), an HTTP request built with `http.NewRequest[WithContext]` and sent with
//!   `.Do(req)`, `http.Get/Post/Head`, and a queue publish (a send on `X.Input()`, or
//!   `SendMessage` / `Produce`). Other client libraries are not recognised.
//! * **Timeouts:** `context.WithTimeout/WithDeadline` in the same function, bound to the call
//!   through the context variable the call uses. A timeout set by a caller, a client default or a
//!   server is not seen, so "no timeout found" means none in that function.
//! * **Error handling:** the `if err != nil` that follows a call, or `_ =`, or a discarded result,
//!   then the callers in the same file, as long as the error is returned.

use std::collections::{BTreeSet, HashMap, HashSet};

use tree_sitter::{Node, Parser};

use crate::ast::{
    children, first_line, hint_from_name, loc, mentions, parent_map, text, unquote, url_path, walk,
};
use crate::model::{
    Action, CallKind, ExtractError, Extraction, Handler, Handling, OutboundCall, Retry, Timeout,
};

const MAX_DEPTH: u8 = 3;
const MAX_SITES: usize = 6;

struct Func<'t> {
    name: String,
    node: Node<'t>,
    body: Node<'t>,
}

struct Ctx<'t, 's> {
    file: &'s str,
    src: &'s str,
    /// Package-level constants only: a constant declared inside a function is not tracked, so a
    /// same-named one elsewhere can never give a call the wrong value.
    consts: HashMap<String, Node<'t>>,
    funcs: Vec<Func<'t>>,
    /// Every call in the file by the name it is called by, with the function it is in: built once,
    /// so following an error up through callers does not rescan the file for each call.
    callers: HashMap<String, Vec<(usize, Node<'t>)>>,
    /// `node id -> parent`, so no code climbs ancestors with the O(depth) `Node::parent()`.
    parents: HashMap<usize, Node<'t>>,
}

impl<'t> Ctx<'t, '_> {
    fn parent(&self, n: Node<'t>) -> Option<Node<'t>> {
        self.parents.get(&n.id()).copied()
    }
}

pub fn extract(file: &str, src: &str) -> Result<Extraction, ExtractError> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_go::LANGUAGE.into())
        .map_err(|e| ExtractError::Parser {
            file: file.to_owned(),
            message: e.to_string(),
        })?;
    let tree = parser
        .parse(src, None)
        .ok_or_else(|| ExtractError::Parser {
            file: file.to_owned(),
            message: "parsing was cancelled".into(),
        })?;
    let root = tree.root_node();
    let mut cx = Ctx {
        file,
        src,
        consts: HashMap::new(),
        funcs: Vec::new(),
        callers: HashMap::new(),
        parents: parent_map(root),
    };
    walk(root, &mut |n| {
        // `parent()` costs the depth of the node, so it is only asked of the few nodes that need it.
        if n.kind() == "const_spec"
            && n.parent()
                .and_then(|p| p.parent())
                .is_some_and(|g| g.kind() == "source_file")
        {
            let mut cursor = n.walk();
            let names: Vec<Node> = n.children_by_field_name("name", &mut cursor).collect();
            let values: Vec<Node> = n
                .child_by_field_name("value")
                .map(children)
                .unwrap_or_default();
            for (name, value) in names.iter().zip(values.iter()) {
                cx.consts.insert(text(*name, src).to_owned(), *value);
            }
        }
        if matches!(n.kind(), "function_declaration" | "method_declaration")
            && let (Some(name), Some(body)) =
                (n.child_by_field_name("name"), n.child_by_field_name("body"))
        {
            cx.funcs.push(Func {
                name: text(name, src).to_owned(),
                node: n,
                body,
            });
        }
    });

    for (gi, g) in cx.funcs.iter().enumerate() {
        let mut found: Vec<(String, Node<'_>)> = Vec::new();
        walk(g.body, &mut |n| {
            if n.kind() == "call_expression"
                && let Some(f) = n.child_by_field_name("function")
            {
                let name = match f.kind() {
                    "identifier" => text(f, src),
                    "selector_expression" => {
                        f.child_by_field_name("field").map_or("", |x| text(x, src))
                    }
                    _ => "",
                };
                if !name.is_empty() {
                    found.push((name.to_owned(), n));
                }
            }
        });
        for (name, node) in found {
            cx.callers.entry(name).or_default().push((gi, node));
        }
    }

    let mut out = Extraction {
        file: file.to_owned(),
        ..Extraction::default()
    };
    handlers(&cx, root, &mut out);
    for i in 0..cx.funcs.len() {
        calls_in(&cx, i, &mut out);
    }
    Ok(out)
}

fn handlers(cx: &Ctx<'_, '_>, root: Node<'_>, out: &mut Extraction) {
    for f in &cx.funcs {
        if f.node.kind() != "method_declaration" {
            continue;
        }
        let Some(params) = f.node.child_by_field_name("parameters") else {
            continue;
        };
        let types: Vec<String> = children(params)
            .into_iter()
            .filter(|p| p.kind() == "parameter_declaration")
            .filter_map(|p| p.child_by_field_name("type"))
            .map(|t| text(t, cx.src).to_owned())
            .collect();
        let is_handler = types.len() == 2
            && types[0] == "context.Context"
            && types[1].starts_with('*')
            && types[1].ends_with("Request")
            && !types[1].to_lowercase().contains("health");
        if is_handler {
            out.handlers.push(Handler {
                name: f.name.clone(),
                function: f.name.clone(),
                loc: loc(cx.file, f.node),
                symbol: f.name.clone(),
            });
        }
    }
    // net/http registrations: http.HandleFunc("/path", fn).
    walk(root, &mut |n| {
        if n.kind() != "call_expression" {
            return;
        }
        let Some(callee) = n.child_by_field_name("function") else {
            return;
        };
        let callee_text = text(callee, cx.src);
        if !(callee_text.ends_with(".HandleFunc") || callee_text.ends_with(".Handle")) {
            return;
        }
        let args = n
            .child_by_field_name("arguments")
            .map(children)
            .unwrap_or_default();
        if let (Some(pattern), Some(handler)) = (args.first(), args.get(1))
            && pattern.kind() == "interpreted_string_literal"
        {
            let function = text(*handler, cx.src);
            out.handlers.push(Handler {
                name: unquote(text(*pattern, cx.src)).to_owned(),
                function: function.rsplit('.').next().unwrap_or(function).to_owned(),
                loc: loc(cx.file, n),
                symbol: first_line(callee_text),
            });
        }
    });
}

/// The value of a duration expression in milliseconds, if it can be worked out.
fn millis(cx: &Ctx<'_, '_>, n: Node<'_>, depth: u8, shadow: &HashSet<String>) -> Option<u64> {
    if depth > 6 {
        return None;
    }
    let t = text(n, cx.src);
    match n.kind() {
        "parenthesized_expression" => children(n)
            .first()
            .and_then(|c| millis(cx, *c, depth + 1, shadow)),
        "int_literal" => t.replace('_', "").parse().ok(),
        // A name the function declares itself may shadow a package constant of the same name:
        // then the value is not known, rather than the wrong one.
        "identifier" if shadow.contains(t) => None,
        "identifier" => cx
            .consts
            .get(t)
            .and_then(|v| millis(cx, *v, depth + 1, shadow)),
        "selector_expression" => {
            let unit = n.child_by_field_name("field").map(|f| text(f, cx.src))?;
            let pkg = n.child_by_field_name("operand").map(|o| text(o, cx.src))?;
            if pkg != "time" {
                return None;
            }
            match unit {
                "Millisecond" => Some(1),
                "Second" => Some(1_000),
                "Minute" => Some(60_000),
                "Hour" => Some(3_600_000),
                _ => None,
            }
        }
        "binary_expression" => {
            let op = n.child_by_field_name("operator").map(|o| text(o, cx.src))?;
            let (l, r) = (
                n.child_by_field_name("left")?,
                n.child_by_field_name("right")?,
            );
            if op != "*" {
                return None;
            }
            // One side is a plain count, the other a duration.
            match (
                millis_count(cx, l, depth + 1),
                millis_count(cx, r, depth + 1),
            ) {
                (Some(a), None) => millis(cx, r, depth + 1, shadow).and_then(|b| a.checked_mul(b)),
                (None, Some(b)) => millis(cx, l, depth + 1, shadow).and_then(|a| a.checked_mul(b)),
                (Some(a), Some(b)) => a.checked_mul(b),
                (None, None) => None,
            }
        }
        _ => None,
    }
}

/// A plain integer (a count of some unit), not a duration.
fn millis_count(cx: &Ctx<'_, '_>, n: Node<'_>, depth: u8) -> Option<u64> {
    if depth > 8 {
        return None;
    }
    match n.kind() {
        "int_literal" => text(n, cx.src).replace('_', "").parse().ok(),
        "parenthesized_expression" => children(n)
            .first()
            .and_then(|c| millis_count(cx, *c, depth + 1)),
        // time.Duration(30) is a count of 30 of whatever unit it is multiplied by.
        "call_expression" => {
            let f = n.child_by_field_name("function")?;
            if text(f, cx.src) == "time.Duration" {
                let a = n.child_by_field_name("arguments").map(children)?;
                a.first().and_then(|c| millis_count(cx, *c, depth + 1))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The part of a URL expression that names the service: the first field or identifier in it.
fn url_parts(cx: &Ctx<'_, '_>, url: Node<'_>) -> (Option<String>, Option<String>) {
    let mut hint = None;
    let mut path = None;
    walk(url, &mut |n| {
        if hint.is_none() && matches!(n.kind(), "selector_expression" | "identifier") {
            let name = text(n, cx.src);
            if let Some(h) = hint_from_name(name) {
                hint = Some(h);
            }
        }
        if path.is_none() && n.kind() == "interpreted_string_literal" {
            path = url_path(unquote(text(n, cx.src)));
        }
    });
    (hint, path)
}

fn is_ctx_timeout(callee: &str) -> bool {
    callee.ends_with("WithTimeout") || callee.ends_with("WithDeadline")
}

/// A request built but not yet sent: `req, err := http.NewRequestWithContext(ctx, "POST", url, ...)`.
struct Pending {
    method: String,
    hint: Option<String>,
    ctx_var: Option<String>,
}

fn calls_in(cx: &Ctx<'_, '_>, idx: usize, out: &mut Extraction) {
    let func = &cx.funcs[idx];
    // Names this function declares: they hide a package-level constant of the same name.
    let mut shadow: HashSet<String> = HashSet::new();
    walk(func.node, &mut |n| match n.kind() {
        "short_var_declaration" => {
            if let Some(l) = n.child_by_field_name("left") {
                shadow.extend(children(l).into_iter().map(|c| text(c, cx.src).to_owned()));
            }
        }
        "var_spec" | "const_spec" | "parameter_declaration" => {
            let mut cur = n.walk();
            let names: Vec<String> = n
                .children_by_field_name("name", &mut cur)
                .map(|c| text(c, cx.src).to_owned())
                .collect();
            shadow.extend(names);
        }
        _ => {}
    });
    let mut ctx_timeouts: HashMap<String, Timeout> = HashMap::new();
    let mut pending: HashMap<String, Pending> = HashMap::new();
    let mut retries: Option<Retry> = None;
    let mut found: Vec<(Node<'_>, OutboundCall)> = Vec::new();

    walk(func.body, &mut |n| match n.kind() {
        "short_var_declaration" | "assignment_statement" => {
            let (Some(left), Some(right)) = (
                n.child_by_field_name("left"),
                n.child_by_field_name("right"),
            ) else {
                return;
            };
            let l = children(left);
            let rv = children(right);
            let Some(call) = rv.first().filter(|c| c.kind() == "call_expression") else {
                return;
            };
            let callee = call
                .child_by_field_name("function")
                .map(|f| text(f, cx.src))
                .unwrap_or("");
            let args = call
                .child_by_field_name("arguments")
                .map(children)
                .unwrap_or_default();
            if is_ctx_timeout(callee)
                && let (Some(var), Some(expr)) = (l.first(), args.get(1))
            {
                ctx_timeouts.insert(
                    text(*var, cx.src).to_owned(),
                    Timeout {
                        millis: millis(cx, *expr, 0, &shadow),
                        expr: first_line(text(*expr, cx.src)),
                        loc: loc(cx.file, n),
                        symbol: first_line(callee),
                    },
                );
            }
            if matches!(callee, "http.NewRequestWithContext" | "http.NewRequest")
                && let Some(var) = l.first()
            {
                let with_ctx = callee == "http.NewRequestWithContext";
                let off = usize::from(with_ctx);
                let verb = args
                    .get(off)
                    .map(|a| unquote(text(*a, cx.src)).to_owned())
                    .unwrap_or_default();
                let (hint, path) = args
                    .get(off + 1)
                    .map_or((None, None), |u| url_parts(cx, *u));
                pending.insert(
                    text(*var, cx.src).to_owned(),
                    Pending {
                        method: match path {
                            Some(p) => format!("{verb} {p}"),
                            None => verb,
                        },
                        hint,
                        ctx_var: with_ctx
                            .then(|| args.first().map(|a| text(*a, cx.src).to_owned()))
                            .flatten(),
                    },
                );
            }
        }
        "call_expression" => {
            let Some(callee_node) = n.child_by_field_name("function") else {
                return;
            };
            let callee = text(callee_node, cx.src);
            let args = n
                .child_by_field_name("arguments")
                .map(children)
                .unwrap_or_default();
            let lower = callee.to_lowercase();
            if (lower.contains("retry") || lower.contains("retries")) && retries.is_none() {
                retries = Some(Retry {
                    attempts: args
                        .iter()
                        .find_map(|a| millis_count(cx, *a, 0))
                        .and_then(|v| u32::try_from(v).ok()),
                    setting: first_line(callee),
                    loc: loc(cx.file, n),
                    symbol: first_line(callee),
                });
            }
            // gRPC client call: x.Method(ctx, &pkg.MethodRequest{...}).
            if callee_node.kind() == "selector_expression"
                && args.len() >= 2
                && args[0].kind() == "identifier"
                && is_request_literal(cx, args[1])
            {
                let client = callee_node
                    .child_by_field_name("operand")
                    .map(|o| text(o, cx.src))
                    .unwrap_or("");
                let method = callee_node
                    .child_by_field_name("field")
                    .map(|o| text(o, cx.src))
                    .unwrap_or("");
                let ctx_var = text(args[0], cx.src).to_owned();
                found.push((
                    n,
                    OutboundCall {
                        function: func.name.clone(),
                        client: client.to_owned(),
                        method: method.to_owned(),
                        kind: CallKind::Grpc,
                        target_hint: hint_from_name(client),
                        loc: loc(cx.file, n),
                        symbol: first_line(callee),
                        timeout: ctx_timeouts.get(&ctx_var).cloned(),
                        retries: None,
                        handling: Vec::new(),
                    },
                ));
            }
            // An HTTP request sent: client.Do(req) for a request built above.
            if callee.ends_with(".Do")
                && let Some(arg) = args.first()
                && let Some(p) = pending.get(text(*arg, cx.src))
            {
                let client = callee_node
                    .child_by_field_name("operand")
                    .map(|o| text(o, cx.src))
                    .unwrap_or("");
                found.push((
                    n,
                    OutboundCall {
                        function: func.name.clone(),
                        client: client.to_owned(),
                        method: p.method.clone(),
                        kind: CallKind::Http,
                        target_hint: p.hint.clone(),
                        loc: loc(cx.file, n),
                        symbol: first_line(callee),
                        timeout: p
                            .ctx_var
                            .as_ref()
                            .and_then(|v| ctx_timeouts.get(v).cloned()),
                        retries: None,
                        handling: Vec::new(),
                    },
                ));
            }
            // http.Get(url) and friends send in one step.
            if let Some(verb) = ["Get", "Post", "Head", "PostForm"]
                .iter()
                .find(|v| callee == format!("http.{v}"))
                && let Some(url) = args.first()
            {
                let (hint, path) = url_parts(cx, *url);
                found.push((
                    n,
                    OutboundCall {
                        function: func.name.clone(),
                        client: "http".into(),
                        method: match path {
                            Some(p) => format!("{} {p}", verb.to_uppercase()),
                            None => verb.to_uppercase(),
                        },
                        kind: CallKind::Http,
                        target_hint: hint,
                        loc: loc(cx.file, n),
                        symbol: first_line(callee),
                        timeout: None,
                        retries: None,
                        handling: Vec::new(),
                    },
                ));
            }
            if callee.ends_with(".SendMessage") || callee.ends_with(".Produce") {
                found.push((n, queue_call(cx, func, n, callee, callee_node)));
            }
        }
        "send_statement" => {
            if let Some(ch) = n.child_by_field_name("channel") {
                let t = text(ch, cx.src);
                if t.ends_with(".Input()") {
                    let client = t.trim_end_matches(".Input()");
                    found.push((
                        n,
                        OutboundCall {
                            function: func.name.clone(),
                            client: client.to_owned(),
                            method: "publish".into(),
                            kind: CallKind::Queue,
                            target_hint: queue_hint(client),
                            loc: loc(cx.file, n),
                            symbol: first_line(t),
                            timeout: None,
                            retries: None,
                            handling: Vec::new(),
                        },
                    ));
                }
            }
        }
        _ => {}
    });

    for (node, mut call) in found {
        call.retries.clone_from(&retries);
        call.handling = handling_for(cx, idx, node, call.kind, &mut BTreeSet::new(), 0);
        out.calls.push(call);
    }
}

fn queue_hint(client: &str) -> Option<String> {
    client
        .to_lowercase()
        .contains("kafka")
        .then(|| "kafka".to_owned())
}

fn queue_call(
    cx: &Ctx<'_, '_>,
    func: &Func<'_>,
    n: Node<'_>,
    callee: &str,
    callee_node: Node<'_>,
) -> OutboundCall {
    let client = callee_node
        .child_by_field_name("operand")
        .map(|o| text(o, cx.src))
        .unwrap_or("");
    OutboundCall {
        function: func.name.clone(),
        client: client.to_owned(),
        method: "publish".into(),
        kind: CallKind::Queue,
        target_hint: queue_hint(client),
        loc: loc(cx.file, n),
        symbol: first_line(callee),
        timeout: None,
        retries: None,
        handling: Vec::new(),
    }
}

/// `&pkg.XRequest{...}` or `pkg.XRequest{...}`.
fn is_request_literal(cx: &Ctx<'_, '_>, n: Node<'_>) -> bool {
    let lit = if n.kind() == "unary_expression" {
        n.child_by_field_name("operand")
    } else {
        Some(n)
    };
    lit.filter(|l| l.kind() == "composite_literal")
        .and_then(|l| l.child_by_field_name("type"))
        .is_some_and(|t| text(t, cx.src).ends_with("Request"))
}

const STATEMENTS: [&str; 7] = [
    "short_var_declaration",
    "assignment_statement",
    "expression_statement",
    "return_statement",
    "send_statement",
    "go_statement",
    "defer_statement",
];

/// The statement a call is directly the value of (`x, err := call`, `_ = call`, `call`, `return
/// call`); `None` if the call is nested inside a larger expression, where nothing can be said.
fn direct_statement<'t>(cx: &Ctx<'t, '_>, call: Node<'t>) -> Option<Node<'t>> {
    let mut n = call;
    let mut hops = 0;
    while let Some(p) = cx.parent(n) {
        hops += 1;
        if STATEMENTS.contains(&p.kind()) {
            return (hops <= 2).then_some(p);
        }
        if !matches!(p.kind(), "expression_list" | "parenthesized_expression") {
            return None;
        }
        n = p;
    }
    None
}

/// What happens to the error of the call at `call`, in the function `idx`, and then in its callers.
fn handling_for<'t>(
    cx: &Ctx<'t, '_>,
    idx: usize,
    call: Node<'t>,
    kind: CallKind,
    seen: &mut BTreeSet<usize>,
    depth: u8,
) -> Vec<Handling> {
    let func = &cx.funcs[idx];
    let step = if kind == CallKind::Queue {
        queue_handling(cx, idx)
    } else {
        site_handling(cx, call)
    };
    let Some((action, node, symbol)) = step else {
        return Vec::new();
    };
    let mut steps = vec![Handling {
        function: func.name.clone(),
        depth,
        action,
        loc: loc(cx.file, node),
        symbol,
    }];
    if action == Action::Returned && depth < MAX_DEPTH && seen.insert(idx) {
        // The error goes up: look at each caller in this file.
        for (gi, site) in cx
            .callers
            .get(&func.name)
            .into_iter()
            .flatten()
            .filter(|(gi, _)| *gi != idx)
            .take(MAX_SITES)
        {
            steps.extend(handling_for(
                cx,
                *gi,
                *site,
                CallKind::Grpc,
                seen,
                depth + 1,
            ));
        }
    }
    steps
}

/// A queue publish reports errors on a channel: look for a `case ... := <-X.Errors():` in the
/// function and classify its body.
fn queue_handling<'t>(cx: &Ctx<'t, '_>, idx: usize) -> Option<(Action, Node<'t>, String)> {
    let mut found = None;
    walk(cx.funcs[idx].body, &mut |n| {
        if found.is_none()
            && n.kind() == "communication_case"
            && text(n, cx.src)
                .lines()
                .next()
                .is_some_and(|l| l.contains(".Errors()"))
        {
            let action = classify_nodes(cx, &children(n), None);
            found = Some((action, n, first_line(text(n, cx.src))));
        }
    });
    found
}

/// Whether `stmt` assigns to `var` (so an error held in `var` is overwritten).
fn reassigns(cx: &Ctx<'_, '_>, stmt: Node<'_>, var: &str) -> bool {
    matches!(
        stmt.kind(),
        "short_var_declaration" | "assignment_statement"
    ) && stmt
        .child_by_field_name("left")
        .is_some_and(|l| mentions(text(l, cx.src), var))
}

/// The action, the node to cite and a symbol for the statement a call sits in.
fn site_handling<'t>(cx: &Ctx<'t, '_>, call: Node<'t>) -> Option<(Action, Node<'t>, String)> {
    let stmt = direct_statement(cx, call)?;
    let first = |n: Node<'_>| first_line(text(n, cx.src));
    match stmt.kind() {
        "return_statement" => Some((Action::Returned, stmt, first(stmt))),
        "expression_statement" | "go_statement" | "defer_statement" => {
            Some((Action::Ignored, stmt, first(stmt)))
        }
        "short_var_declaration" | "assignment_statement" => {
            let left = children(stmt.child_by_field_name("left")?);
            let err_var = text(*left.last()?, cx.src);
            if err_var == "_" {
                return Some((Action::Ignored, stmt, first(stmt)));
            }
            // `if _, err := call; err != nil {` : the check is the if itself.
            if let Some(p) = cx.parent(stmt)
                && p.kind() == "if_statement"
                && let Some(action) = if_action(cx, p, err_var)
            {
                return Some((action, p, first(p)));
            }
            // Otherwise the statements that follow should check `err`, until it is overwritten.
            let mut next = stmt.next_named_sibling();
            for _ in 0..6 {
                let Some(n) = next else { break };
                if reassigns(cx, n, err_var) {
                    break; // a later call replaced the error: this one was never looked at
                }
                if n.kind() == "if_statement"
                    && let Some(cond) = n.child_by_field_name("condition")
                    && mentions(text(cond, cx.src), err_var)
                    && let Some(action) = if_action(cx, n, err_var)
                {
                    return Some((action, n, first(n)));
                }
                // `return err` or `return x, err` with no check in between.
                if n.kind() == "return_statement" && mentions(text(n, cx.src), err_var) {
                    return Some((Action::Returned, n, first(n)));
                }
                next = n.next_named_sibling();
            }
            // The error was never looked at.
            Some((Action::Ignored, stmt, first(stmt)))
        }
        _ => None,
    }
}

/// What an `if` on `err` does when the error is present: the body of `err != nil`, or the `else` of
/// `err == nil`. `None` if the `if` does not say (an `err == nil` with no `else`).
fn if_action(cx: &Ctx<'_, '_>, node: Node<'_>, err_var: &str) -> Option<Action> {
    let cond = text(node.child_by_field_name("condition")?, cx.src);
    let block = if cond.contains("== nil") {
        node.child_by_field_name("alternative")?
    } else {
        node.child_by_field_name("consequence")?
    };
    let stmts = if block.kind() == "block" {
        children(block)
    } else {
        vec![block]
    };
    Some(classify_nodes(cx, &stmts, Some(err_var)))
}

/// What a block does with an error: returns it, logs it, stops the process, carries on with a
/// default, or does nothing.
fn classify_nodes(cx: &Ctx<'_, '_>, stmts: &[Node<'_>], err_var: Option<&str>) -> Action {
    let mut returns = false;
    let mut returns_error = false;
    let mut logs = false;
    let mut fatal = false;
    for s in stmts {
        walk(*s, &mut |n| match n.kind() {
            // A closure's own returns are not this block's.
            "return_statement" if !inside_closure(cx, n, *s) => {
                returns = true;
                let t = text(n, cx.src);
                if err_var.is_some_and(|v| mentions(t, v))
                    || ["Errorf", "errors.New", "status.", "Err("]
                        .iter()
                        .any(|k| t.contains(k))
                {
                    returns_error = true;
                }
            }
            "call_expression" => {
                let f = n
                    .child_by_field_name("function")
                    .map(|f| text(f, cx.src))
                    .unwrap_or("");
                if f == "panic"
                    || f.ends_with(".Fatal")
                    || f.ends_with(".Fatalf")
                    || f.ends_with("os.Exit")
                {
                    fatal = true;
                }
                if f.starts_with("logger.")
                    || f.starts_with("log.")
                    || f.starts_with("slog.")
                    || f.contains(".Logger")
                {
                    logs = true;
                }
            }
            _ => {}
        });
    }
    if fatal {
        Action::Panics
    } else if returns_error {
        Action::Returned
    } else if logs {
        Action::LoggedOnly
    } else if returns {
        // Returns, but not the error: the caller is told nothing went wrong.
        Action::Defaulted
    } else {
        Action::Ignored
    }
}

fn inside_closure<'t>(cx: &Ctx<'t, '_>, n: Node<'t>, root: Node<'t>) -> bool {
    let mut cur = cx.parent(n);
    while let Some(p) = cur {
        if p.id() == root.id() {
            return false;
        }
        if p.kind() == "func_literal" {
            return true;
        }
        cur = cx.parent(p);
    }
    false
}
