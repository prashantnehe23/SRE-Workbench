//! The declared architecture (S3.1, R3): docker-compose files and proto definitions, read by a
//! parser, no model involved.
//!
//! * A compose service is a `Service` fact.
//! * An environment variable that names an address, such as `CART_ADDR` or `FLAGD_HOST`, is a
//!   declared `CALLS` edge from the service that has the variable to the service the name (or the
//!   value) points at. The protocol comes from the value's scheme (`http://`), from the target
//!   being a proto service (gRPC), or from the target being a queue; otherwise it is `unknown`.
//!   `depends_on` is start-up order, not a call, and is not read.
//! * A compose file lists variable *names*; their values live in an env file that this parser is
//!   never given (R12), so a target is usually guessed from the variable's name. Such a guess has
//!   lower confidence than a target the value itself names.
//!
//! Every fact has `source = manifest`, a `Manifest` evidence node naming the file and the key, and
//! stage `topology`. These are candidates: S3.5 reconciles them with trace-derived facts.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_yaml_ng::Value;
use sre_core::{
    CallMode, Calls, Confidence, Evidence, EvidenceLocator, EvidenceRef, FactEnvelope, Id, Service,
    Source, Stage, Timestamp,
};

/// Variable-name endings that mark an address.
const ADDRESS_SUFFIXES: [&str; 4] = ["_ADDR", "_ADDRESS", "_HOST", "_URL"];

#[derive(Debug, Clone, PartialEq)]
pub enum ManifestError {
    Yaml {
        file: String,
        message: String,
    },
    NoServices {
        file: String,
    },
    Proto {
        file: String,
        line: usize,
        message: String,
    },
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Yaml { file, message } => write!(f, "{file}: not valid YAML: {message}"),
            Self::NoServices { file } => write!(f, "{file}: no `services` section"),
            Self::Proto {
                file,
                line,
                message,
            } => write!(f, "{file}:{line}: {message}"),
        }
    }
}

impl std::error::Error for ManifestError {}

/// One compose service: its name, the file that declared it and its environment.
#[derive(Debug, Clone, PartialEq)]
pub struct ComposeService {
    pub name: String,
    pub file: String,
    pub environment: Vec<EnvVar>,
    /// The `build` section, if the service has one.
    pub build: Option<Build>,
}

/// A compose `build` section. Either field may hold an unresolved `${VARIABLE}`.
#[derive(Debug, Clone, PartialEq)]
pub struct Build {
    pub context: Option<String>,
    pub dockerfile: Option<String>,
}

/// One environment entry, with the file that declared it.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvVar {
    pub name: String,
    /// A variable listed without a value has none.
    pub value: Option<String>,
    pub file: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComposeFile {
    pub file: String,
    pub services: Vec<ComposeService>,
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Parse a compose file.
pub fn parse_compose(text: &str, file: &str) -> Result<ComposeFile, ManifestError> {
    let yaml_err = |e: serde_yaml_ng::Error| ManifestError::Yaml {
        file: file.to_owned(),
        message: e.to_string(),
    };
    let mut doc: Value = serde_yaml_ng::from_str(text).map_err(yaml_err)?;
    // Resolve `<<: *anchor` merge keys, which compose files use to share settings.
    doc.apply_merge().map_err(yaml_err)?;
    let services = doc
        .get("services")
        .and_then(Value::as_mapping)
        .ok_or_else(|| ManifestError::NoServices {
            file: file.to_owned(),
        })?;
    let mut out = Vec::new();
    for (name, body) in services {
        let Some(name) = name.as_str() else { continue };
        let mut environment = Vec::new();
        match body.get("environment") {
            Some(Value::Sequence(items)) => {
                for item in items {
                    let Some(item) = scalar(item) else { continue };
                    match item.split_once('=') {
                        Some((k, v)) => environment.push(EnvVar {
                            name: k.to_owned(),
                            value: Some(v.to_owned()),
                            file: file.to_owned(),
                        }),
                        None => environment.push(EnvVar {
                            name: item,
                            value: None,
                            file: file.to_owned(),
                        }),
                    }
                }
            }
            Some(Value::Mapping(map)) => {
                for (k, v) in map {
                    if let Some(k) = k.as_str() {
                        environment.push(EnvVar {
                            name: k.to_owned(),
                            value: scalar(v),
                            file: file.to_owned(),
                        });
                    }
                }
            }
            _ => {}
        }
        // `build: ./dir` or `build: {context, dockerfile}`.
        let build = match body.get("build") {
            Some(Value::String(context)) => Some(Build {
                context: Some(context.clone()),
                dockerfile: None,
            }),
            Some(b @ Value::Mapping(_)) => Some(Build {
                context: b.get("context").and_then(scalar),
                dockerfile: b.get("dockerfile").and_then(scalar),
            }),
            _ => None,
        };
        out.push(ComposeService {
            name: name.to_owned(),
            file: file.to_owned(),
            environment,
            build,
        });
    }
    Ok(ComposeFile {
        file: file.to_owned(),
        services: out,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProtoService {
    pub name: String,
    pub rpcs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProtoFile {
    pub file: String,
    pub services: Vec<ProtoService>,
}

/// Remove `//` and `/* */` comments, keeping line breaks so line numbers stay right.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_block = false;
    let mut in_line = false;
    while let Some(c) = chars.next() {
        if in_block {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_block = false;
            } else if c == '\n' {
                out.push('\n');
            }
        } else if in_line {
            if c == '\n' {
                in_line = false;
                out.push('\n');
            }
        } else if c == '/' && chars.peek() == Some(&'/') {
            in_line = true;
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            in_block = true;
        } else {
            out.push(c);
        }
    }
    out
}

/// Put every `{`, `}` and `;` that is outside a string literal on a line of its own, and turn
/// tabs into spaces, so the line-based reader below sees one statement per line.
fn one_statement_per_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in text.chars() {
        if let Some(q) = quote {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q || c == '\n' {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                out.push(c);
            }
            '{' => out.push_str("{\n"),
            '}' => out.push_str("\n}\n"),
            ';' => out.push_str(";\n"),
            '\t' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// Parse the `service` blocks of a proto file: their names and rpc names.
pub fn parse_proto(text: &str, file: &str) -> Result<ProtoFile, ManifestError> {
    let clean = one_statement_per_line(&strip_comments(text));
    let mut services = Vec::new();
    let mut current: Option<(ProtoService, usize)> = None;
    let mut depth = 0usize;
    for (i, line) in clean.lines().enumerate() {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        let t = collapsed.as_str();
        if current.is_none() {
            if let Some(rest) = t.strip_prefix("service ") {
                let name = rest.split(['{', ' ']).next().unwrap_or("").trim();
                if !name.is_empty() {
                    current = Some((
                        ProtoService {
                            name: name.to_owned(),
                            rpcs: Vec::new(),
                        },
                        i + 1,
                    ));
                    depth = t
                        .matches('{')
                        .count()
                        .saturating_sub(t.matches('}').count());
                    if depth == 0
                        && t.contains('}')
                        && let Some((s, _)) = current.take()
                    {
                        services.push(s);
                    }
                }
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("rpc ") {
            let name = rest.split(['(', ' ']).next().unwrap_or("").trim();
            if let Some((s, _)) = current.as_mut()
                && !name.is_empty()
            {
                s.rpcs.push(name.to_owned());
            }
        }
        depth += t.matches('{').count();
        depth = depth.saturating_sub(t.matches('}').count());
        if depth == 0
            && let Some((s, _)) = current.take()
        {
            services.push(s);
        }
    }
    if let Some((s, line)) = current {
        return Err(ManifestError::Proto {
            file: file.to_owned(),
            line,
            message: format!("service {} is never closed", s.name),
        });
    }
    Ok(ProtoFile {
        file: file.to_owned(),
        services,
    })
}

/// A declared service with the evidence for it.
#[derive(Debug, Clone, PartialEq)]
pub struct DeclaredService {
    pub service: Service,
    pub evidence: Evidence,
}

/// A declared call with the evidence for it.
#[derive(Debug, Clone, PartialEq)]
pub struct DeclaredCall {
    pub calls: Calls,
    pub evidence: Evidence,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Declared {
    pub services: Vec<DeclaredService>,
    pub calls: Vec<DeclaredCall>,
}

/// `ProductCatalogService` to `product-catalog`.
fn kebab(proto_service: &str) -> String {
    let base = proto_service
        .strip_suffix("Service")
        .unwrap_or(proto_service);
    let mut out = String::new();
    for (i, c) in base.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push('-');
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// The host a variable's value points at: `http://shipping:50050` and `cart:7070` give the host.
/// A value with an unresolved `${...}` has no usable host.
fn host_of(value: &str) -> Option<(String, Option<String>)> {
    if value.contains("${") || value.trim().is_empty() {
        return None;
    }
    let (scheme, rest) = match value.split_once("://") {
        Some((s, r)) => (Some(s.to_owned()), r),
        None => (None, value),
    };
    let authority = rest.split('/').next()?;
    // Drop any `user:password@` so the credential is never mistaken for a host (or kept).
    let authority = authority.rsplit('@').next()?;
    let host = authority.split(':').next()?.trim();
    (!host.is_empty()).then(|| (host.to_owned(), scheme))
}

fn envelope(evidence: &Id, confidence: f64, now: Timestamp) -> Option<FactEnvelope> {
    Some(FactEnvelope::new(
        Source::Manifest,
        Confidence::new(confidence).ok()?,
        EvidenceRef::new(evidence.as_str()).ok()?,
        Stage::Topology,
        now,
    ))
}

fn evidence_node(file: &str, key: &str, confidence: f64, now: Timestamp) -> Option<Evidence> {
    let id = Id::new(format!("evidence:manifest:{file}:{key}")).ok()?;
    let envelope = envelope(&id, confidence, now)?;
    Some(Evidence {
        id,
        locator: EvidenceLocator::Manifest {
            file: file.to_owned(),
            key: key.to_owned(),
        },
        envelope,
    })
}

/// The declared services and calls of one or more compose files (a later file adds to a service
/// of the same name), using `protos` to recognise gRPC targets.
pub fn declared(compose: &[ComposeFile], protos: &[ProtoFile], now: Timestamp) -> Declared {
    // Merge services by name, keeping the first file that declared each.
    let mut order: Vec<String> = Vec::new();
    let mut merged: BTreeMap<String, ComposeService> = BTreeMap::new();
    for file in compose {
        for s in &file.services {
            match merged.get_mut(&s.name) {
                Some(existing) => existing.environment.extend(s.environment.iter().cloned()),
                None => {
                    order.push(s.name.clone());
                    merged.insert(s.name.clone(), s.clone());
                }
            }
        }
    }
    let grpc_targets: BTreeSet<String> = protos
        .iter()
        .flat_map(|p| p.services.iter())
        .map(|s| kebab(&s.name))
        .collect();

    let mut services = Vec::new();
    for name in &order {
        let s = &merged[name];
        let (Some(evidence), Ok(id)) = (
            evidence_node(&s.file, &format!("services.{name}"), 1.0, now),
            Id::new(format!("service:{name}")),
        ) else {
            continue;
        };
        let Some(envelope) = envelope(&evidence.id, 1.0, now) else {
            continue;
        };
        services.push(DeclaredService {
            service: Service {
                id,
                name: name.clone(),
                envelope,
            },
            evidence,
        });
    }

    let mut calls = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut used_keys: BTreeSet<String> = BTreeSet::new();
    for name in &order {
        let s = &merged[name];
        for EnvVar {
            name: var,
            value,
            file,
        } in &s.environment
        {
            let Some(stem) = ADDRESS_SUFFIXES
                .iter()
                .find_map(|suf| var.strip_suffix(suf))
            else {
                continue;
            };
            // Prefer the host the value names. A value that names some other host (an external
            // address) means the variable does not point at our service, whatever its name says.
            // With no usable value, fall back to the name of the variable.
            let from_value = value.as_deref().and_then(host_of);
            let (target, scheme, confidence) = match &from_value {
                Some((host, scheme)) if merged.contains_key(host) => {
                    (host.clone(), scheme.clone(), 0.9)
                }
                Some(_) => continue,
                None => {
                    let guess = stem.to_lowercase();
                    let hyphen = guess.replace('_', "-");
                    let target = if merged.contains_key(&hyphen) {
                        hyphen
                    } else {
                        guess
                    };
                    (target, None, 0.7)
                }
            };
            if target == *name || !merged.contains_key(&target) {
                continue;
            }
            if !seen.insert((name.clone(), target.clone())) {
                continue;
            }
            let (protocol, mode) =
                if target == "kafka" || matches!(scheme.as_deref(), Some("kafka" | "plaintext")) {
                    ("kafka", CallMode::Async)
                } else if matches!(scheme.as_deref(), Some("http" | "https")) {
                    ("http", CallMode::Sync)
                } else if grpc_targets.contains(&target) {
                    ("grpc", CallMode::Sync)
                } else {
                    ("unknown", CallMode::Sync)
                };
            let mut key = format!("services.{name}.environment.{var}");
            // Two entries with one variable name (a later file, or a map and a list) must not
            // share evidence.
            if !used_keys.insert(format!("{file}:{key}")) {
                key = format!("{key}@{target}");
                used_keys.insert(format!("{file}:{key}"));
            }
            let (Some(evidence), Ok(from), Ok(to)) = (
                evidence_node(file, &key, confidence, now),
                Id::new(format!("service:{name}")),
                Id::new(format!("service:{target}")),
            ) else {
                continue;
            };
            let Some(envelope) = envelope(&evidence.id, confidence, now) else {
                continue;
            };
            calls.push(DeclaredCall {
                calls: Calls {
                    from,
                    to,
                    protocol: protocol.to_owned(),
                    mode,
                    call_count: None,
                    timeout_ms: None,
                    retries: None,
                    envelope,
                },
                evidence,
            });
        }
    }
    Declared { services, calls }
}
