//! An HTTP stub (S8.1): routes with a status, a body, a latency distribution and an error rate,
//! served on loopback only (R19). The random draws come from a seeded generator, so the same seed
//! and the same sequence of requests give the same latencies and errors.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, Response, StatusCode};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// The longest latency a route may be configured with, so a typo cannot hang a run.
const MAX_LATENCY_MS: f64 = 60_000.0;

/// How long a route takes to answer, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Latency {
    /// Always `ms`.
    Fixed { ms: f64 },
    /// Evenly between `min_ms` and `max_ms`.
    Uniform { min_ms: f64, max_ms: f64 },
    /// Log-normal: half the answers are faster than `median_ms`; `sigma` is the spread of the
    /// logarithm (0.3 is a gentle tail, 1.0 a heavy one).
    LogNormal { median_ms: f64, sigma: f64 },
}

fn default_method() -> String {
    "GET".to_owned()
}

fn default_error_status() -> u16 {
    500
}

/// One route of the stub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Route {
    /// The HTTP method; `GET` when left out.
    #[serde(default = "default_method")]
    pub method: String,
    /// The path, starting with `/`; matched exactly.
    pub path: String,
    /// The status of a normal answer.
    pub status: u16,
    /// The body of a normal answer.
    #[serde(default)]
    pub body: String,
    pub latency: Latency,
    /// The share of requests, from 0 to 1, that get `error_status` and an empty body instead.
    #[serde(default)]
    pub error_rate: f64,
    /// The status of an injected error; 500 when left out.
    #[serde(default = "default_error_status")]
    pub error_status: u16,
}

/// The stub's routes and the seed of its random draws.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StubConfig {
    pub routes: Vec<Route>,
    #[serde(default)]
    pub seed: u64,
}

/// Why the stub could not start.
#[derive(Debug)]
pub enum StubError {
    /// The address is not a loopback address (R19).
    NotLoopback(SocketAddr),
    /// The configuration cannot be served; says which part.
    Invalid(String),
    /// The socket could not be opened.
    Bind(SocketAddr, std::io::Error),
}

impl std::fmt::Display for StubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StubError::NotLoopback(a) => write!(
                f,
                "the stub listens on loopback addresses only (R19); {a} is not one"
            ),
            StubError::Invalid(m) => write!(f, "the stub configuration is not valid: {m}"),
            StubError::Bind(a, e) => write!(f, "the stub could not listen on {a}: {e}"),
        }
    }
}

impl std::error::Error for StubError {}

fn check_status(what: &str, s: u16) -> Result<(), StubError> {
    StatusCode::from_u16(s)
        .map(|_| ())
        .map_err(|_| StubError::Invalid(format!("{what} status {s} is not an HTTP status")))
}

fn check_ms(what: &str, ms: f64) -> Result<(), StubError> {
    if ms.is_finite() && (0.0..=MAX_LATENCY_MS).contains(&ms) {
        Ok(())
    } else {
        Err(StubError::Invalid(format!(
            "{what} latency {ms} ms must be between 0 and {MAX_LATENCY_MS} ms"
        )))
    }
}

impl Route {
    fn check(&self) -> Result<(), StubError> {
        if !self.path.starts_with('/') {
            return Err(StubError::Invalid(format!(
                "route path `{}` must start with `/`",
                self.path
            )));
        }
        if axum::http::Method::from_bytes(self.method.as_bytes()).is_err() {
            return Err(StubError::Invalid(format!(
                "route {} has the method `{}`, which is not an HTTP method",
                self.path, self.method
            )));
        }
        check_status("the", self.status)?;
        check_status("the error", self.error_status)?;
        if !(0.0..=1.0).contains(&self.error_rate) {
            return Err(StubError::Invalid(format!(
                "error_rate {} must be between 0 and 1",
                self.error_rate
            )));
        }
        match self.latency {
            Latency::Fixed { ms } => check_ms("fixed", ms),
            Latency::Uniform { min_ms, max_ms } => {
                check_ms("uniform", min_ms)?;
                check_ms("uniform", max_ms)?;
                if min_ms > max_ms {
                    return Err(StubError::Invalid(format!(
                        "uniform latency needs min_ms ({min_ms}) not above max_ms ({max_ms})"
                    )));
                }
                Ok(())
            }
            Latency::LogNormal { median_ms, sigma } => {
                if !(median_ms.is_finite() && median_ms > 0.0 && median_ms <= MAX_LATENCY_MS) {
                    return Err(StubError::Invalid(format!(
                        "log-normal latency needs a median above 0 and up to {MAX_LATENCY_MS} ms, got {median_ms}"
                    )));
                }
                if !(sigma.is_finite() && (0.0..=3.0).contains(&sigma)) {
                    return Err(StubError::Invalid(format!(
                        "log-normal latency needs sigma between 0 and 3, got {sigma}"
                    )));
                }
                Ok(())
            }
        }
    }
}

/// A standard normal draw (Box-Muller).
fn standard_normal(rng: &mut StdRng) -> f64 {
    let u1: f64 = 1.0 - rng.random::<f64>(); // in (0, 1], so the logarithm is finite
    let u2: f64 = rng.random();
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

/// The latency of one answer in milliseconds, and whether it is an injected error. Both are drawn
/// together so the sequence of draws does not depend on how requests interleave.
fn draw(rng: &mut StdRng, r: &Route) -> (f64, bool) {
    let ms = match r.latency {
        Latency::Fixed { ms } => ms,
        Latency::Uniform { min_ms, max_ms } => min_ms + (max_ms - min_ms) * rng.random::<f64>(),
        Latency::LogNormal { median_ms, sigma } => {
            (median_ms * (sigma * standard_normal(rng)).exp()).min(MAX_LATENCY_MS)
        }
    };
    let error = rng.random::<f64>() < r.error_rate;
    (ms, error)
}

struct Shared {
    routes: HashMap<(String, String), Route>,
    rng: Mutex<StdRng>,
}

async fn serve_route(State(shared): State<Arc<Shared>>, req: Request<Body>) -> Response<Body> {
    let key = (
        req.method().as_str().to_owned(),
        req.uri().path().to_owned(),
    );
    let Some(route) = shared.routes.get(&key) else {
        return reply(StatusCode::NOT_FOUND, String::new());
    };
    let (ms, error) = {
        let mut rng = shared.rng.lock().unwrap_or_else(PoisonError::into_inner);
        draw(&mut rng, route)
    };
    tokio::time::sleep(Duration::from_secs_f64(ms / 1000.0)).await;
    if error {
        reply_with(route.error_status, String::new())
    } else {
        reply_with(route.status, route.body.clone())
    }
}

fn reply_with(status: u16, body: String) -> Response<Body> {
    reply(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        body,
    )
}

fn reply(status: StatusCode, body: String) -> Response<Body> {
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    resp
}

/// A running stub. Dropping it without [`Stub::shutdown`] leaves the server running until the
/// runtime ends.
#[derive(Debug)]
pub struct Stub {
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Stub {
    /// Start serving `config` on `addr`, which must be a loopback address (R19); port 0 picks a
    /// free port, read it back with [`Stub::addr`].
    pub async fn start(config: StubConfig, addr: SocketAddr) -> Result<Stub, StubError> {
        if !addr.ip().is_loopback() {
            return Err(StubError::NotLoopback(addr));
        }
        let mut routes = HashMap::new();
        for r in config.routes {
            r.check()?;
            routes.insert((r.method.to_ascii_uppercase(), r.path.clone()), r);
        }
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|e| StubError::Bind(addr, e))?;
        let bound = listener
            .local_addr()
            .map_err(|e| StubError::Bind(addr, e))?;
        let shared = Arc::new(Shared {
            routes,
            rng: Mutex::new(StdRng::seed_from_u64(config.seed)),
        });
        let app = Router::new().fallback(serve_route).with_state(shared);
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await;
        });
        Ok(Stub {
            addr: bound,
            stop: Some(stop),
            task,
        })
    }

    /// The address the stub listens on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stop serving and wait until the server has finished.
    pub async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = (&mut self.task).await;
    }
}
