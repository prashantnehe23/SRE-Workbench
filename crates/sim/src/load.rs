//! An open-loop load generator (S8.3, R16).
//!
//! Requests start at fixed times, `start + i / rate`, whatever the target is doing: a slow target
//! does not slow the arrivals, so the baseline is not flattered when the target struggles. Each
//! latency is measured from the time the request was due, not from when it was actually sent, so a
//! generator that falls behind shows it instead of hiding it.
//!
//! Targets must be on the [`Allowlist`] (loopback by default) and are checked before anything is
//! resolved or sent. Plain HTTP/1.1 only.

use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::Uri;
use hyper::header::{HeaderName, HeaderValue};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;

/// The run stops after this many connection failures in a row.
pub const MAX_CONSECUTIVE_FAILURES: u32 = 20;
/// The highest arrival rate accepted (the design targets 500 a second from a laptop).
pub const MAX_RATE_PER_SEC: u32 = 5_000;
/// The longest run accepted, in milliseconds (one hour).
pub const MAX_DURATION_MS: u64 = 3_600_000;

/// Why a run could not start or finish.
#[derive(Debug)]
pub enum LoadError {
    /// The target is not on the allowlist (R16); nothing was sent.
    NotAllowed(String),
    /// The plan cannot be run; says which part.
    Invalid(String),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::NotAllowed(m) => write!(f, "the target is not allowed (R16): {m}"),
            LoadError::Invalid(m) => write!(f, "the load plan is not valid: {m}"),
        }
    }
}

impl std::error::Error for LoadError {}

/// The hosts the generator may send to. The default is loopback.
#[derive(Debug, Clone, Default)]
pub struct Allowlist {
    loopback: bool,
    hosts: HashSet<String>,
}

impl Allowlist {
    /// Loopback addresses (`127.0.0.0/8`, `::1`) and the name `localhost`.
    pub fn loopback() -> Allowlist {
        Allowlist {
            loopback: true,
            hosts: HashSet::new(),
        }
    }

    /// Only these hosts (IP addresses or names), not loopback.
    pub fn only<I, S>(hosts: I) -> Allowlist
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut a = Allowlist::default();
        for h in hosts {
            a = a.allow(h.as_ref());
        }
        a
    }

    /// Also allow this host, an IP address or a name (matched whole, not by suffix).
    #[must_use]
    pub fn allow(mut self, host: &str) -> Allowlist {
        self.hosts.insert(host.trim().to_ascii_lowercase());
        self
    }

    fn permits(&self, host: &str) -> bool {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let host = host.to_ascii_lowercase();
        if self.hosts.contains(&host) {
            return true;
        }
        if !self.loopback {
            return false;
        }
        host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }

    /// Check a URL against the list without resolving or contacting anything. Only `http` URLs
    /// are accepted.
    pub fn check(&self, url: &str) -> Result<Uri, LoadError> {
        let uri: Uri = url
            .parse()
            .map_err(|e| LoadError::NotAllowed(format!("`{url}` is not a URL: {e}")))?;
        if uri.scheme_str() != Some("http") {
            return Err(LoadError::NotAllowed(format!(
                "`{url}` must be a plain http URL; TLS targets are not supported"
            )));
        }
        let host = uri
            .host()
            .ok_or_else(|| LoadError::NotAllowed(format!("`{url}` has no host")))?;
        if self.permits(host) {
            Ok(uri)
        } else {
            Err(LoadError::NotAllowed(format!(
                "host `{host}` is not on the allowlist"
            )))
        }
    }
}

/// A value a template variable takes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Variable {
    /// Always this text.
    Fixed { value: String },
    /// One of these, picked at random.
    OneOf { values: Vec<String> },
    /// A whole number from `min` to `max`, both included.
    RandomInt { min: i64, max: i64 },
}

fn default_timeout_ms() -> u64 {
    5_000
}

/// What to send, where and how fast.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadConfig {
    /// `http://host:port/path`.
    pub url: String,
    pub method: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// The body, with `{{name}}` placeholders: `{{seq}}` is the request's number from 0, the rest
    /// come from `variables`.
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub variables: BTreeMap<String, Variable>,
    /// Requests started per second.
    pub rate_per_sec: u32,
    /// How long requests keep being started, in milliseconds.
    pub duration_ms: u64,
    /// How long one request may take before it is recorded as timed out.
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Seed for the random variables.
    #[serde(default)]
    pub seed: u64,
}

/// How one request ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum Outcome {
    /// An answer arrived with this HTTP status.
    Status(u16),
    /// No answer, because the connection failed (refused, reset, closed early).
    ConnectionFailed(String),
    /// No complete answer within the timeout.
    TimedOut,
}

/// One request's result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// The request's number, from 0.
    pub seq: u64,
    /// When it was due, in milliseconds after the run started.
    pub scheduled_ms: f64,
    /// From when it was due to the end of its answer, in milliseconds.
    pub latency_ms: f64,
    pub outcome: Outcome,
}

/// The result of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadReport {
    /// Always `synthetic` (R8): these numbers come from a simulation.
    pub origin: String,
    /// How many requests the plan had.
    pub planned: u64,
    /// How many were started. Less than `planned` only if the run aborted.
    pub sent: u64,
    /// One per finished request. After an abort, requests still in flight are dropped.
    pub samples: Vec<Sample>,
    /// Why the run stopped early, if it did.
    pub aborted: Option<String>,
    pub elapsed_ms: f64,
}

/// Counts connection failures in a row.
#[derive(Debug)]
pub struct FailureStreak {
    limit: u32,
    run: u32,
}

impl FailureStreak {
    pub fn new(limit: u32) -> FailureStreak {
        FailureStreak { limit, run: 0 }
    }

    /// Record one outcome; true once `limit` connection failures have come in a row. Any answer
    /// resets the count, a timeout neither adds to it nor resets it.
    pub fn record(&mut self, outcome: &Outcome) -> bool {
        match outcome {
            Outcome::ConnectionFailed(_) => self.run += 1,
            Outcome::Status(_) => self.run = 0,
            Outcome::TimedOut => {}
        }
        self.run >= self.limit
    }
}

enum Segment {
    Text(String),
    Var(String),
}

fn parse_template(t: &str, known: &dyn Fn(&str) -> bool) -> Result<Vec<Segment>, LoadError> {
    let mut out = Vec::new();
    let mut rest = t;
    while let Some(start) = rest.find("{{") {
        if start > 0 {
            out.push(Segment::Text(rest[..start].to_owned()));
        }
        let after = &rest[start + 2..];
        let end = after
            .find("}}")
            .ok_or_else(|| LoadError::Invalid("the body has a `{{` with no closing `}}`".into()))?;
        let name = after[..end].trim();
        if !known(name) {
            return Err(LoadError::Invalid(format!(
                "the body uses the variable `{name}`, which is not defined"
            )));
        }
        out.push(Segment::Var(name.to_owned()));
        rest = &after[end + 2..];
    }
    if !rest.is_empty() {
        out.push(Segment::Text(rest.to_owned()));
    }
    Ok(out)
}

fn check_variables(vars: &BTreeMap<String, Variable>) -> Result<(), LoadError> {
    for (name, v) in vars {
        if name == "seq" {
            return Err(LoadError::Invalid(
                "`seq` is built in and cannot be redefined".into(),
            ));
        }
        match v {
            Variable::OneOf { values } if values.is_empty() => {
                return Err(LoadError::Invalid(format!(
                    "variable `{name}` has no values"
                )));
            }
            Variable::RandomInt { min, max } if min > max => {
                return Err(LoadError::Invalid(format!(
                    "variable `{name}` has min {min} above max {max}"
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

fn render(
    segments: &[Segment],
    vars: &BTreeMap<String, Variable>,
    seq: u64,
    rng: &mut StdRng,
) -> String {
    let mut out = String::new();
    for s in segments {
        match s {
            Segment::Text(t) => out.push_str(t),
            Segment::Var(name) if name == "seq" => out.push_str(&seq.to_string()),
            Segment::Var(name) => match vars.get(name) {
                Some(Variable::Fixed { value }) => out.push_str(value),
                Some(Variable::OneOf { values }) => {
                    if let Some(v) = values.get(rng.random_range(0..values.len())) {
                        out.push_str(v);
                    }
                }
                Some(Variable::RandomInt { min, max }) => {
                    out.push_str(&rng.random_range(*min..=*max).to_string());
                }
                None => {}
            },
        }
    }
    out
}

fn millis(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Run the plan. The target is checked against `allowlist` first; nothing is resolved or sent
/// until it passes.
pub async fn run(config: LoadConfig, allowlist: &Allowlist) -> Result<LoadReport, LoadError> {
    let uri = allowlist.check(&config.url)?;
    if config.rate_per_sec == 0 || config.rate_per_sec > MAX_RATE_PER_SEC {
        return Err(LoadError::Invalid(format!(
            "the rate must be from 1 to {MAX_RATE_PER_SEC} requests a second, got {}",
            config.rate_per_sec
        )));
    }
    if config.duration_ms == 0 || config.duration_ms > MAX_DURATION_MS {
        return Err(LoadError::Invalid(format!(
            "the duration must be from 1 ms to {MAX_DURATION_MS} ms (one hour), got {}",
            config.duration_ms
        )));
    }
    if config.timeout_ms == 0 {
        return Err(LoadError::Invalid("the timeout must be above 0 ms".into()));
    }
    let method = hyper::Method::from_bytes(config.method.as_bytes())
        .map_err(|_| LoadError::Invalid(format!("`{}` is not an HTTP method", config.method)))?;
    check_variables(&config.variables)?;
    let mut headers = Vec::new();
    for (k, v) in &config.headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|_| LoadError::Invalid(format!("`{k}` is not a header name")))?;
        let value = HeaderValue::from_str(v)
            .map_err(|_| LoadError::Invalid(format!("the value of header `{k}` is not valid")))?;
        headers.push((name, value));
    }
    let known = |n: &str| n == "seq" || config.variables.contains_key(n);
    let template = parse_template(config.body.as_deref().unwrap_or(""), &known)?;

    let planned = config.rate_per_sec as u64 * config.duration_ms / 1000;
    let timeout = Duration::from_millis(config.timeout_ms);
    let mut connector = HttpConnector::new();
    connector.set_connect_timeout(Some(timeout));
    let client: Client<HttpConnector, Full<Bytes>> =
        Client::builder(TokioExecutor::new()).build(connector);

    let (tx, mut rx) = mpsc::unbounded_channel::<Sample>();
    let mut tasks = JoinSet::new();
    let mut rng = StdRng::seed_from_u64(config.seed);
    let mut streak = FailureStreak::new(MAX_CONSECUTIVE_FAILURES);
    let mut samples = Vec::with_capacity(planned.min(100_000) as usize);
    let mut aborted: Option<String> = None;
    let mut sent = 0u64;
    let start = Instant::now();

    'plan: for seq in 0..planned {
        let offset = Duration::from_nanos(seq * 1_000_000_000 / config.rate_per_sec as u64);
        let due = start + offset;
        // Wait for the due time, taking in finished requests meanwhile. `biased` so that a
        // generator that is behind schedule sends first instead of tidying up.
        loop {
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(due) => break,
                Some(s) = rx.recv() => {
                    let trip = streak.record(&s.outcome);
                    samples.push(s);
                    if trip {
                        aborted = Some(abort_reason());
                        break 'plan;
                    }
                }
            }
        }
        while tasks.try_join_next().is_some() {}
        let body = render(&template, &config.variables, seq, &mut rng);
        let mut req = hyper::Request::builder()
            .method(method.clone())
            .uri(uri.clone());
        for (k, v) in &headers {
            req = req.header(k, v);
        }
        let req = match req.body(Full::new(Bytes::from(body))) {
            Ok(r) => r,
            Err(e) => {
                return Err(LoadError::Invalid(format!(
                    "the request cannot be built: {e}"
                )));
            }
        };
        let client = client.clone();
        let tx = tx.clone();
        sent += 1;
        tasks.spawn(async move {
            let outcome = match tokio::time::timeout(timeout, answer(&client, req)).await {
                Ok(Ok(status)) => Outcome::Status(status),
                Ok(Err(e)) => Outcome::ConnectionFailed(e),
                Err(_) => Outcome::TimedOut,
            };
            let _ = tx.send(Sample {
                seq,
                scheduled_ms: millis(offset),
                latency_ms: millis(due.elapsed()),
                outcome,
            });
        });
    }
    drop(tx);
    if aborted.is_none() {
        // Everything was started: wait for the answers.
        while let Some(s) = rx.recv().await {
            if streak.record(&s.outcome) && aborted.is_none() {
                aborted = Some(abort_reason());
            }
            samples.push(s);
        }
    } else {
        // Stop what is still in flight; keep what had already finished.
        tasks.abort_all();
        while let Ok(s) = rx.try_recv() {
            samples.push(s);
        }
    }
    samples.sort_by_key(|s| s.seq);
    Ok(LoadReport {
        origin: "synthetic".to_owned(),
        planned,
        sent,
        samples,
        aborted,
        elapsed_ms: millis(start.elapsed()),
    })
}

/// Send one request and read its whole answer; the status, or why there was none.
async fn answer(
    client: &Client<HttpConnector, Full<Bytes>>,
    req: hyper::Request<Full<Bytes>>,
) -> Result<u16, String> {
    let resp = client.request(req).await.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    resp.into_body()
        .collect()
        .await
        .map_err(|e| e.to_string())?;
    Ok(status)
}

fn abort_reason() -> String {
    format!("stopped after {MAX_CONSECUTIVE_FAILURES} connection failures in a row")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_success_resets_the_streak_and_a_timeout_does_not_touch_it() {
        let fail = Outcome::ConnectionFailed("refused".into());
        let mut s = FailureStreak::new(20);
        for _ in 0..19 {
            assert!(!s.record(&fail));
        }
        assert!(!s.record(&Outcome::TimedOut));
        assert!(
            !s.record(&Outcome::Status(200)),
            "an answer resets the count"
        );
        for _ in 0..19 {
            assert!(!s.record(&fail));
        }
        assert!(s.record(&fail), "the 20th in a row trips it");
    }
}
