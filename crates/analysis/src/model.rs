//! What the structural extractor finds (S4.2). Plain data, no graph types: a later step turns these
//! into facts with the commit and the service they belong to.
//!
//! Every finding has a [`Loc`] (file and 1-based inclusive line range) and a `symbol`: a short piece
//! of the source text that really occurs on those lines. The fact validator (S2.9) checks that
//! citation, so a symbol is never invented, always cut from the source.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Go,
    JavaScript,
}

impl Language {
    pub fn from_path(path: &str) -> Option<Self> {
        let ext = path.rsplit('.').next()?;
        match ext {
            "go" => Some(Self::Go),
            "js" | "mjs" | "cjs" => Some(Self::JavaScript),
            _ => None,
        }
    }
}

/// A file and a line range (1-based, inclusive).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loc {
    pub file: String,
    pub line_start: u32,
    pub line_end: u32,
}

/// An inbound handler: code that serves a request (a gRPC method or an HTTP route).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handler {
    /// The rpc method or route, as clients know it (`PlaceOrder`, `charge`, `POST /pay`).
    pub name: String,
    /// The function that implements it.
    pub function: String,
    pub loc: Loc,
    pub symbol: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    Grpc,
    Http,
    /// Publishing to a queue.
    Queue,
}

/// A timeout or deadline put on a call, or on the context it uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timeout {
    /// The value in milliseconds, if it could be worked out from the source.
    pub millis: Option<u64>,
    /// The expression as written (`emailRequestTimeout`, `5 * time.Second`).
    pub expr: String,
    pub loc: Loc,
    pub symbol: String,
}

/// A retry setting seen in the function that makes a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retry {
    pub attempts: Option<u32>,
    /// What was seen (`retry.Do`, `maxAttempts`).
    pub setting: String,
    pub loc: Loc,
    pub symbol: String,
}

/// What a piece of code does with an error from a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Passed on to the caller (returned, thrown or handed to a callback).
    Returned,
    /// Written to a log and carried on.
    LoggedOnly,
    /// Dropped: assigned to `_`, discarded, or never checked.
    Ignored,
    /// Caught, and the code carries on as if nothing failed: it returns a default or no error.
    Defaulted,
    /// Stops the process.
    Panics,
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Returned => "returned to the caller",
            Self::LoggedOnly => "only logged, and the work carries on",
            Self::Ignored => "ignored",
            Self::Defaulted => "swallowed: the code carries on with a default as if nothing failed",
            Self::Panics => "fatal: the process stops",
        })
    }
}

/// One step in what happens to an error from a call: first where the call is made (`depth` 0), then
/// in each caller in the same file that receives the error (`depth` 1, 2, 3), for as long as it is
/// returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handling {
    pub function: String,
    pub depth: u8,
    pub action: Action,
    pub loc: Loc,
    pub symbol: String,
}

/// A call from this code to something else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundCall {
    /// The function that makes the call.
    pub function: String,
    /// What it is called on (`cs.paymentSvcClient`, `http`).
    pub client: String,
    /// The rpc method, `VERB /path`, or `publish`.
    pub method: String,
    pub kind: CallKind,
    /// The service this seems to call, from the name of the client or address field
    /// (`paymentSvcClient` gives `payment`); `None` if nothing in the name says.
    pub target_hint: Option<String>,
    pub loc: Loc,
    pub symbol: String,
    /// A timeout found on this call's context in the same function. `None` means none was found
    /// there; it does not prove the call has no deadline (a caller or a default may set one).
    pub timeout: Option<Timeout>,
    pub retries: Option<Retry>,
    pub handling: Vec<Handling>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Extraction {
    pub file: String,
    pub handlers: Vec<Handler>,
    pub calls: Vec<OutboundCall>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractError {
    /// The file's language is not Go or JavaScript.
    UnsupportedLanguage { file: String },
    /// The parser could not be set up or gave up.
    Parser { file: String, message: String },
}

impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedLanguage { file } => {
                write!(f, "{file}: only Go and JavaScript files are analysed")
            }
            Self::Parser { file, message } => write!(f, "{file}: cannot parse: {message}"),
        }
    }
}

impl std::error::Error for ExtractError {}
