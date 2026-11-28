//! Structural extraction for JavaScript (S4.2, R3): the same findings as for Go, read with
//! tree-sitter. What it recognises:
//! * **Handlers:** `server.addService(def, { method: handler })` (gRPC) and Express-style
//!   `app.get('/path', handler)`.
//! * **Outbound calls:** `fetch`, `axios` (`axios(...)`, `axios.get/post/...`), `http(s).request/get`,
//!   a gRPC client method (`someClient.method(...)`), and a queue publish (`producer.send` and
//!   similar). Other libraries are not recognised.
//! * **Timeouts:** a `timeout`/`deadline` option or `AbortSignal.timeout(n)` on the call.
//! * **Error handling:** the `catch` of a surrounding `try`, a `.catch(...)`, an `await` with
//!   nothing catching it (the error goes up), or a result that is dropped; then callers in the same
//!   file while the error goes up.

use std::collections::{BTreeSet, HashMap, HashSet};

use tree_sitter::{Node, Parser};

use crate::ast::{
    children, first_line, hint_from_name, loc, mentions, parent_map, text, unquote, url_host,
    url_path, walk, walk_skipping,
};
use crate::model::{
    Action, CallKind, ExtractError, Extraction, Handler, Handling, OutboundCall, Retry, Timeout,
};

const MAX_DEPTH: u8 = 3;
const MAX_SITES: usize = 6;
const VERBS: [&str; 5] = ["get", "post", "put", "delete", "patch"];

struct Func<'t> {
    name: String,
    /// The whole function (what a handler's location cites).
    node: Node<'t>,
    body: Node<'t>,
}

struct Ctx<'t, 's> {
    file: &'s str,
    src: &'s str,
    /// Module-level numeric constants. A constant inside a function is looked up in that function
    /// only (see `local_consts`), so a same-named one elsewhere cannot give a call the wrong value.
    consts: HashMap<String, Node<'t>>,
    funcs: Vec<Func<'t>>,
    /// Ids of every function body, so one function's walk does not run into a nested one.
    bodies: HashSet<usize>,
    /// Every call in the file by the name it is called by, with the function it is in.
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
        .set_language(&tree_sitter_javascript::LANGUAGE.into())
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
        bodies: HashSet::new(),
        callers: HashMap::new(),
        parents: parent_map(root),
    };
    walk(root, &mut |n| match n.kind() {
        "function_declaration" | "method_definition" => {
            if let (Some(name), Some(body)) =
                (n.child_by_field_name("name"), n.child_by_field_name("body"))
            {
                cx.funcs.push(Func {
                    name: text(name, src).to_owned(),
                    node: n,
                    body,
                });
            }
        }
        "variable_declarator" => {
            if let (Some(name), Some(value)) = (
                n.child_by_field_name("name"),
                n.child_by_field_name("value"),
            ) {
                if is_function(value) {
                    if let Some(body) = value.child_by_field_name("body") {
                        cx.funcs.push(Func {
                            name: text(name, src).to_owned(),
                            node: n,
                            body,
                        });
                    }
                } else if value.kind() == "number"
                    && n.parent()
                        .and_then(|d| d.parent())
                        .is_some_and(|g| g.kind() == "program")
                {
                    cx.consts.insert(text(name, src).to_owned(), value);
                }
            }
        }
        // `module.exports.charge = async request => {...}`
        "assignment_expression" => {
            if let (Some(left), Some(right)) = (
                n.child_by_field_name("left"),
                n.child_by_field_name("right"),
            ) && left.kind() == "member_expression"
                && is_function(right)
                && let (Some(prop), Some(body)) = (
                    left.child_by_field_name("property"),
                    right.child_by_field_name("body"),
                )
            {
                cx.funcs.push(Func {
                    name: text(prop, src).to_owned(),
                    node: n,
                    body,
                });
            }
        }
        _ => {}
    });
    cx.bodies = cx.funcs.iter().map(|f| f.body.id()).collect();
    for gi in 0..cx.funcs.len() {
        let mut found: Vec<(String, Node<'_>)> = Vec::new();
        let body = cx.funcs[gi].body;
        let own = body.id();
        walk_skipping(
            body,
            &|c| c.id() != own && cx.bodies.contains(&c.id()),
            &mut |n| {
                if n.kind() == "call_expression"
                    && let Some(f) = n.child_by_field_name("function")
                {
                    let name = match f.kind() {
                        "identifier" => text(f, src),
                        "member_expression" => f
                            .child_by_field_name("property")
                            .map_or("", |x| text(x, src)),
                        _ => "",
                    };
                    if !name.is_empty() {
                        found.push((name.to_owned(), n));
                    }
                }
            },
        );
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

fn is_function(n: Node<'_>) -> bool {
    matches!(
        n.kind(),
        "arrow_function" | "function_expression" | "function"
    )
}

fn handlers(cx: &Ctx<'_, '_>, root: Node<'_>, out: &mut Extraction) {
    walk(root, &mut |n| {
        if n.kind() != "call_expression" {
            return;
        }
        let Some(callee) = n.child_by_field_name("function") else {
            return;
        };
        if callee.kind() != "member_expression" {
            return;
        }
        let prop = callee
            .child_by_field_name("property")
            .map(|p| text(p, cx.src))
            .unwrap_or("");
        let args = n
            .child_by_field_name("arguments")
            .map(children)
            .unwrap_or_default();
        // gRPC: server.addService(def, { charge: chargeServiceHandler })
        if prop == "addService"
            && let Some(map) = args.get(1).filter(|a| a.kind() == "object")
        {
            for pair in children(*map) {
                let (name, function) = match pair.kind() {
                    "pair" => (
                        pair.child_by_field_name("key")
                            .map(|k| unquote(text(k, cx.src)).to_owned()),
                        pair.child_by_field_name("value")
                            .map(|v| text(v, cx.src).to_owned()),
                    ),
                    "shorthand_property_identifier" => {
                        let t = text(pair, cx.src).to_owned();
                        (Some(t.clone()), Some(t))
                    }
                    _ => continue,
                };
                if let (Some(name), Some(function)) = (name, function) {
                    let decl = cx.funcs.iter().find(|f| f.name == function);
                    out.handlers.push(Handler {
                        name,
                        loc: loc(cx.file, decl.map_or(n, |f| f.node)),
                        symbol: decl
                            .map_or_else(|| first_line(text(callee, cx.src)), |f| f.name.clone()),
                        function,
                    });
                }
            }
        }
        // Express: app.get('/path', handler)
        let receiver = callee
            .child_by_field_name("object")
            .map(|o| text(o, cx.src).to_lowercase())
            .unwrap_or_default();
        // `axios.get('/x')` and `cache.get('/k')` are not routes: the receiver must look like a server.
        let looks_like_server = ["app", "router", "route", "server"]
            .iter()
            .any(|w| receiver.contains(w))
            && !["axios", "client", "cache", "http"]
                .iter()
                .any(|w| receiver.contains(w));
        if VERBS.contains(&prop)
            && looks_like_server
            && let Some(path) = args.first().filter(|a| a.kind() == "string")
            && unquote(text(*path, cx.src)).starts_with('/')
        {
            let function = args
                .last()
                .filter(|a| a.kind() == "identifier")
                .map_or_else(|| "anonymous".to_owned(), |a| text(*a, cx.src).to_owned());
            out.handlers.push(Handler {
                name: format!("{} {}", prop.to_uppercase(), unquote(text(*path, cx.src))),
                function,
                loc: loc(cx.file, n),
                symbol: first_line(text(callee, cx.src)),
            });
        }
    });
}

fn number(cx: &Ctx<'_, '_>, local: &HashMap<String, u64>, n: Node<'_>, depth: u8) -> Option<u64> {
    if depth > 8 {
        return None;
    }
    match n.kind() {
        "number" => text(n, cx.src).replace('_', "").parse().ok(),
        "identifier" | "shorthand_property_identifier" => {
            let name = text(n, cx.src);
            local.get(name).copied().or_else(|| {
                cx.consts
                    .get(name)
                    .and_then(|v| number(cx, local, *v, depth + 1))
            })
        }
        "parenthesized_expression" => children(n)
            .first()
            .and_then(|c| number(cx, local, *c, depth + 1)),
        _ => None,
    }
}

/// `{ key: value }` pairs of an object literal.
fn pairs<'t>(cx: &Ctx<'t, '_>, obj: Node<'t>) -> Vec<(String, Node<'t>)> {
    children(obj)
        .into_iter()
        .filter_map(|p| match p.kind() {
            "pair" => Some((
                unquote(text(p.child_by_field_name("key")?, cx.src)).to_owned(),
                p.child_by_field_name("value")?,
            )),
            // `{ timeout }` means `{ timeout: timeout }`.
            "shorthand_property_identifier" => Some((text(p, cx.src).to_owned(), p)),
            _ => None,
        })
        .collect()
}

/// Numeric constants declared inside one function, by name (not those of nested functions).
fn local_consts(cx: &Ctx<'_, '_>, body: Node<'_>) -> HashMap<String, u64> {
    let own = body.id();
    let mut out = HashMap::new();
    walk_skipping(
        body,
        &|c| c.id() != own && cx.bodies.contains(&c.id()),
        &mut |n| {
            if n.kind() == "variable_declarator"
                && let (Some(name), Some(value)) = (
                    n.child_by_field_name("name"),
                    n.child_by_field_name("value"),
                )
                && value.kind() == "number"
                && let Ok(v) = text(value, cx.src).replace('_', "").parse::<u64>()
            {
                out.insert(text(name, cx.src).to_owned(), v);
            }
        },
    );
    out
}

fn calls_in(cx: &Ctx<'_, '_>, idx: usize, out: &mut Extraction) {
    let func = &cx.funcs[idx];
    let mut found: Vec<(Node<'_>, OutboundCall)> = Vec::new();
    let mut retry_call: Option<Retry> = None;
    let local = local_consts(cx, func.body);
    let own_body = func.body.id();
    walk_skipping(
        func.body,
        &|c| c.id() != own_body && cx.bodies.contains(&c.id()),
        &mut |n| {
            if n.kind() != "call_expression" {
                return;
            }
            let Some(callee_node) = n.child_by_field_name("function") else {
                return;
            };
            let callee = text(callee_node, cx.src);
            let args = n
                .child_by_field_name("arguments")
                .map(children)
                .unwrap_or_default();
            let lower = callee.to_lowercase();
            if (lower.contains("retry") || lower.contains("retries")) && retry_call.is_none() {
                retry_call = Some(Retry {
                    attempts: args
                        .iter()
                        .find_map(|a| number(cx, &local, *a, 0))
                        .and_then(|v| u32::try_from(v).ok()),
                    setting: first_line(callee),
                    loc: loc(cx.file, n),
                    symbol: first_line(callee),
                });
            }
            let opts: Vec<(String, Node<'_>)> = args
                .iter()
                .filter(|a| a.kind() == "object")
                .flat_map(|o| pairs(cx, *o))
                .collect();
            let member = (callee_node.kind() == "member_expression").then(|| {
                (
                    callee_node
                        .child_by_field_name("object")
                        .map(|o| text(o, cx.src))
                        .unwrap_or(""),
                    callee_node
                        .child_by_field_name("property")
                        .map(|p| text(p, cx.src))
                        .unwrap_or(""),
                )
            });

            let mut call: Option<(CallKind, String, String, Option<String>)> = None; // kind, client, method, hint
            if callee == "fetch"
                && let Some(url) = args.first()
            {
                let verb = opts
                    .iter()
                    .find(|(k, _)| k == "method")
                    .map_or("GET".to_owned(), |(_, v)| {
                        unquote(text(*v, cx.src)).to_uppercase()
                    });
                let (hint, path) = url_parts(cx, *url);
                call = Some((
                    CallKind::Http,
                    "fetch".into(),
                    method_text(&verb, path),
                    hint,
                ));
            } else if let Some((obj, prop)) = member {
                let obj_last = obj.rsplit('.').next().unwrap_or(obj);
                if (obj_last == "axios" || obj_last == "got")
                    && (VERBS.contains(&prop) || prop == "request")
                {
                    let url = args.first();
                    let (hint, path) = url.map_or((None, None), |u| url_parts(cx, *u));
                    call = Some((
                        CallKind::Http,
                        obj.to_owned(),
                        method_text(&prop.to_uppercase(), path),
                        hint,
                    ));
                } else if matches!(obj_last, "http" | "https") && matches!(prop, "request" | "get")
                {
                    let (hint, path) = args.first().map_or((None, None), |u| url_parts(cx, *u));
                    call = Some((
                        CallKind::Http,
                        obj.to_owned(),
                        method_text(&prop.to_uppercase(), path),
                        hint,
                    ));
                } else if (obj_last.ends_with("Client") || obj_last.ends_with("client"))
                    && prop.chars().next().is_some_and(char::is_lowercase)
                    && !matches!(
                        prop,
                        "close" | "end" | "on" | "once" | "emit" | "then" | "catch"
                    )
                    && ![
                        "redis", "cache", "db", "mongo", "sql", "pg", "s3", "memcache",
                    ]
                    .iter()
                    .any(|w| obj_last.to_lowercase().contains(w))
                    && !args.is_empty()
                {
                    call = Some((
                        CallKind::Grpc,
                        obj.to_owned(),
                        prop.to_owned(),
                        hint_from_name(obj_last),
                    ));
                } else if matches!(prop, "send" | "publish" | "sendToQueue" | "sendMessage")
                    && ["producer", "channel", "kafka", "queue", "amqp"]
                        .iter()
                        .any(|w| obj.to_lowercase().contains(w))
                {
                    let hint = obj
                        .to_lowercase()
                        .contains("kafka")
                        .then(|| "kafka".to_owned());
                    call = Some((CallKind::Queue, obj.to_owned(), "publish".into(), hint));
                }
            } else if callee == "axios"
                && let Some(url) = args.first()
            {
                let (hint, path) = url_parts(cx, *url);
                call = Some((
                    CallKind::Http,
                    "axios".into(),
                    method_text("GET", path),
                    hint,
                ));
            }
            if let Some((kind, client, method, target_hint)) = call {
                let timeout = timeout_of(cx, &local, n, &opts);
                let retries = opts
                    .iter()
                    .find(|(k, _)| {
                        matches!(
                            k.as_str(),
                            "retries" | "retry" | "maxRetries" | "attempts" | "retryCount"
                        )
                    })
                    .map(|(k, v)| Retry {
                        attempts: number(cx, &local, *v, 0).and_then(|x| u32::try_from(x).ok()),
                        setting: k.clone(),
                        loc: loc(cx.file, *v),
                        symbol: first_line(text(*v, cx.src)),
                    });
                found.push((
                    n,
                    OutboundCall {
                        function: func.name.clone(),
                        client,
                        method,
                        kind,
                        target_hint,
                        loc: loc(cx.file, n),
                        symbol: first_line(callee),
                        timeout,
                        retries,
                        handling: Vec::new(),
                    },
                ));
            }
        },
    );
    for (node, mut call) in found {
        if call.retries.is_none() {
            call.retries.clone_from(&retry_call);
        }
        call.handling = handling_for(cx, idx, node, &mut BTreeSet::new(), 0);
        out.calls.push(call);
    }
}

fn method_text(verb: &str, path: Option<String>) -> String {
    match path {
        Some(p) => format!("{verb} {p}"),
        None => verb.to_owned(),
    }
}

fn url_parts(cx: &Ctx<'_, '_>, url: Node<'_>) -> (Option<String>, Option<String>) {
    let mut hint = None;
    let mut path = None;
    walk(url, &mut |n| {
        let t = text(n, cx.src);
        if hint.is_none() && matches!(n.kind(), "member_expression" | "identifier") {
            hint = hint_from_name(t);
        }
        // A string or the text of a template: `'http://rates:8080/rates'`, `${base}/send`.
        if matches!(n.kind(), "string" | "string_fragment") {
            let s = unquote(t).trim();
            if hint.is_none() {
                hint = url_host(s).map(str::to_owned);
            }
            if path.is_none() {
                path = url_path(s);
            }
        }
    });
    (hint, path)
}

fn timeout_of(
    cx: &Ctx<'_, '_>,
    local: &HashMap<String, u64>,
    call: Node<'_>,
    opts: &[(String, Node<'_>)],
) -> Option<Timeout> {
    for (k, v) in opts {
        if matches!(k.as_str(), "timeout" | "deadline") {
            return Some(Timeout {
                millis: number(cx, local, *v, 0),
                expr: first_line(text(*v, cx.src)),
                loc: loc(cx.file, *v),
                symbol: first_line(text(*v, cx.src)),
            });
        }
    }
    let mut found = None;
    walk(call, &mut |n| {
        if found.is_none() && n.kind() == "call_expression" {
            let f = n
                .child_by_field_name("function")
                .map(|f| text(f, cx.src))
                .unwrap_or("");
            if f == "AbortSignal.timeout" {
                let args = n
                    .child_by_field_name("arguments")
                    .map(children)
                    .unwrap_or_default();
                found = Some(Timeout {
                    millis: args.first().and_then(|a| number(cx, local, *a, 0)),
                    expr: first_line(text(n, cx.src)),
                    loc: loc(cx.file, n),
                    symbol: first_line(f),
                });
            }
        }
    });
    found
}

/// What happens to the error of the call at `call` made in function `idx`, then in its callers.
fn handling_for<'t>(
    cx: &Ctx<'t, '_>,
    idx: usize,
    call: Node<'t>,
    seen: &mut BTreeSet<usize>,
    depth: u8,
) -> Vec<Handling> {
    let func = &cx.funcs[idx];
    let Some((action, node, symbol)) = site_handling(cx, call) else {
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
        for (gi, site) in cx
            .callers
            .get(&func.name)
            .into_iter()
            .flatten()
            .filter(|(gi, _)| *gi != idx)
            .take(MAX_SITES)
        {
            steps.extend(handling_for(cx, *gi, *site, seen, depth + 1));
        }
    }
    steps
}

/// The action, the node to cite and a symbol, for the way the error of a call is handled.
fn site_handling<'t>(cx: &Ctx<'t, '_>, call: Node<'t>) -> Option<(Action, Node<'t>, String)> {
    // `.catch(handler)` chained on the call or on the awaited call.
    let mut top = call;
    let mut awaited = false;
    if let Some(p) = cx.parent(top)
        && p.kind() == "await_expression"
    {
        top = p;
        awaited = true;
    }
    // call(...).catch(fn)
    if let Some(p) = cx.parent(call)
        && p.kind() == "member_expression"
        && p.child_by_field_name("property")
            .is_some_and(|x| text(x, cx.src) == "catch")
        && let Some(outer) = cx.parent(p)
        && outer.kind() == "call_expression"
        && let Some(handler) = outer
            .child_by_field_name("arguments")
            .and_then(|a| children(a).into_iter().next())
    {
        let body = handler.child_by_field_name("body").unwrap_or(handler);
        let action = classify(cx, body);
        return Some((action, outer, first_line(text(outer, cx.src))));
    }
    // try { ... call ... } catch (e) { ... }
    let mut cur = cx.parent(top);
    while let Some(n) = cur {
        if n.kind() == "try_statement"
            && let Some(body) = n.child_by_field_name("body")
            && contains(body, top)
            && let Some(catch) = n.child_by_field_name("handler")
        {
            let block = catch.child_by_field_name("body").unwrap_or(catch);
            let param = catch
                .child_by_field_name("parameter")
                .map(|p| text(p, cx.src));
            let action = classify_with(cx, block, param);
            return Some((action, catch, first_line(text(catch, cx.src))));
        }
        if matches!(
            n.kind(),
            "function_declaration" | "arrow_function" | "function_expression" | "method_definition"
        ) {
            break;
        }
        cur = cx.parent(n);
    }
    // No catch: the statement the call is in.
    let stmt = {
        let mut n = top;
        loop {
            let p = cx.parent(n)?;
            match p.kind() {
                "expression_statement"
                | "return_statement"
                | "variable_declarator"
                | "lexical_declaration" => break p,
                "parenthesized_expression" | "await_expression" => n = p,
                _ => return None,
            }
        }
    };
    let first = first_line(text(stmt, cx.src));
    match stmt.kind() {
        "return_statement" => Some((Action::Returned, stmt, first)),
        // `await call` with no catch: the rejection goes up to the caller.
        "expression_statement" | "variable_declarator" | "lexical_declaration"
            if awaited || stmt.kind() != "expression_statement" && stmt_has_await(stmt) =>
        {
            Some((Action::Returned, stmt, first))
        }
        // A bare call whose promise nobody waits for.
        "expression_statement" => Some((Action::Ignored, stmt, first)),
        _ => None,
    }
}

fn stmt_has_await(stmt: Node<'_>) -> bool {
    let mut found = false;
    walk(stmt, &mut |n| found |= n.kind() == "await_expression");
    found
}

fn contains(outer: Node<'_>, inner: Node<'_>) -> bool {
    outer.start_byte() <= inner.start_byte() && inner.end_byte() <= outer.end_byte()
}

fn classify(cx: &Ctx<'_, '_>, block: Node<'_>) -> Action {
    classify_with(cx, block, None)
}

/// What a catch block (or a `.catch` handler) does with the error.
fn classify_with(cx: &Ctx<'_, '_>, block: Node<'_>, param: Option<&str>) -> Action {
    let mut throws = false;
    let mut returns_it = false;
    let mut returns_other = false;
    let mut logs = false;
    let mut fatal = false;
    walk(block, &mut |n| match n.kind() {
        "throw_statement" => throws = true,
        "return_statement" => {
            let t = text(n, cx.src);
            if param.is_some_and(|p| mentions(t, p)) {
                returns_it = true;
            } else {
                returns_other = true;
            }
        }
        "call_expression" => {
            let f = n
                .child_by_field_name("function")
                .map(|f| text(f, cx.src))
                .unwrap_or("");
            let args = n
                .child_by_field_name("arguments")
                .map(|a| text(a, cx.src))
                .unwrap_or("");
            if f == "process.exit" {
                fatal = true;
            }
            // callback(err) and reject(err) hand the error on.
            if (f == "callback" || f == "cb" || f == "reject" || f == "next")
                && !args.starts_with("(null")
                && args != "()"
            {
                returns_it = true;
            }
            if f.starts_with("logger.") || f.starts_with("console.") || f.starts_with("log.") {
                logs = true;
            }
        }
        _ => {}
    });
    if fatal {
        Action::Panics
    } else if throws || returns_it {
        Action::Returned
    } else if logs {
        Action::LoggedOnly
    } else if returns_other {
        // Returns normally with something else: the caller is told nothing went wrong.
        Action::Defaulted
    } else {
        Action::Ignored
    }
}
