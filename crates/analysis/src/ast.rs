//! Small helpers over tree-sitter nodes, shared by the Go and JavaScript extractors.

use std::collections::HashMap;

use tree_sitter::Node;

use crate::model::Loc;

pub(crate) fn text<'a>(n: Node<'_>, src: &'a str) -> &'a str {
    src.get(n.byte_range()).unwrap_or("")
}

/// The first line of a node's text, trimmed and cut to a short length. It is text that really
/// occurs on the node's first line, so it is safe to cite as a symbol.
pub(crate) fn first_line(s: &str) -> String {
    let line = s.lines().next().unwrap_or("").trim();
    line.chars().take(120).collect()
}

pub(crate) fn loc(file: &str, n: Node<'_>) -> Loc {
    Loc {
        file: file.to_owned(),
        line_start: n.start_position().row as u32 + 1,
        line_end: n.end_position().row as u32 + 1,
    }
}

/// Visit `n` and everything below it, in source order. It is iterative: a file can be nested
/// deeper than the call stack allows (minified or generated code), and that must not abort the run.
pub(crate) fn walk<'t>(n: Node<'t>, f: &mut impl FnMut(Node<'t>)) {
    walk_skipping(n, &|_| false, f);
}

/// [`walk`], not descending into the nodes `skip` picks (the root itself is always visited).
pub(crate) fn walk_skipping<'t>(
    n: Node<'t>,
    skip: &dyn Fn(Node<'t>) -> bool,
    f: &mut impl FnMut(Node<'t>),
) {
    let mut stack = vec![n];
    while let Some(cur) = stack.pop() {
        f(cur);
        for i in (0..cur.child_count()).rev() {
            if let Some(c) = cur.child(i)
                && !skip(c)
            {
                stack.push(c);
            }
        }
    }
}

pub(crate) fn children<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    (0..n.named_child_count())
        .filter_map(|i| n.named_child(i))
        .collect()
}

/// `paymentSvcClient` to `payment`, `productCatalogSvcClient` to `product-catalog`: the service a
/// client or address field is named after. `None` if nothing is left once the usual endings
/// (`Client`, `Svc`, `Addr`, ...) are taken off.
pub(crate) fn hint_from_name(name: &str) -> Option<String> {
    const SUFFIXES: [&str; 12] = [
        "SvcClient",
        "SvcAddr",
        "ServiceClient",
        "ServiceAddr",
        "Client",
        "Service",
        "Svc",
        "Addr",
        "Address",
        "URL",
        "Url",
        "Endpoint",
    ];
    let name = name.rsplit('.').next().unwrap_or(name);
    // UPPER_SNAKE environment variable names: `EMAIL_ADDR` is `email`.
    if name.contains('_')
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        const ENV: [&str; 5] = ["_ADDR", "_ADDRESS", "_URL", "_HOST", "_ENDPOINT"];
        let stem = ENV.iter().find_map(|s| name.strip_suffix(s))?;
        return (!stem.is_empty()).then(|| stem.to_lowercase().replace('_', "-"));
    }
    let stem = SUFFIXES
        .iter()
        .find_map(|s| name.strip_suffix(s))
        .unwrap_or(name);
    if stem.is_empty() || !stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let mut out = String::new();
    for (i, c) in stem.chars().enumerate() {
        if c == '_' {
            out.push('-');
        } else if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// `"abc"` or `'abc'` without the quotes.
pub(crate) fn unquote(s: &str) -> &str {
    s.trim_matches(|c| c == '"' || c == '\'' || c == '`')
}

/// Whether `ident` appears in `text` as a whole identifier, not as part of a longer word.
pub(crate) fn mentions(text: &str, ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    text.match_indices(ident).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + ident.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

/// The path of a URL or path literal: `/send` stays `/send`, `http://host:8080/rates` gives
/// `/rates`; anything else gives `None`.
pub(crate) fn url_path(s: &str) -> Option<String> {
    let rest = match s.split_once("://") {
        Some((_, rest)) => {
            let i = rest.find('/')?;
            &rest[i..]
        }
        None => s,
    };
    rest.starts_with('/').then(|| rest.to_owned())
}

/// The host of `scheme://host:port/...`, if the literal is a full URL.
pub(crate) fn url_host(s: &str) -> Option<&str> {
    let (_, rest) = s.split_once("://")?;
    let host = rest.split(['/', ':']).next()?;
    (!host.is_empty()).then_some(host)
}

/// `node id -> parent`, built once per file. `Node::parent()` costs the depth of the node, so code
/// that climbs ancestors from many nodes of a deeply nested file would be quadratic or worse.
pub(crate) fn parent_map<'t>(root: Node<'t>) -> HashMap<usize, Node<'t>> {
    let mut map = HashMap::new();
    let mut stack = vec![root];
    while let Some(cur) = stack.pop() {
        for i in 0..cur.child_count() {
            if let Some(c) = cur.child(i) {
                map.insert(c.id(), cur);
                stack.push(c);
            }
        }
    }
    map
}
