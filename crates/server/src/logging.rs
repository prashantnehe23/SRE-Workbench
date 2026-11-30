//! The workbench's log output (R12). Every line goes through the [`Redactor`] before it is written,
//! so a key or private key that ends up in a message never reaches the log. Nothing else in the
//! workspace prints to the console; a test fails if it does.

use std::fmt::Display;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use sre_core::redact::Redactor;

use crate::redaction::SharedRedactor;

/// Writes one JSON object per line: `{"ts": <unix ms>, "level": ..., "msg": ...}`.
pub struct Logger {
    redactor: SharedRedactor,
    sink: Mutex<Box<dyn Write + Send>>,
}

impl Logger {
    pub fn new(redactor: Arc<Redactor>, sink: Box<dyn Write + Send>) -> Self {
        Self::shared(SharedRedactor::new((*redactor).clone()), sink)
    }

    /// A logger whose redactor can change while it runs: keys typed into Settings are covered as
    /// soon as they are saved.
    pub fn shared(redactor: SharedRedactor, sink: Box<dyn Write + Send>) -> Self {
        Self {
            redactor,
            sink: Mutex::new(sink),
        }
    }

    /// Log to standard error.
    pub fn stderr(redactor: Arc<Redactor>) -> Self {
        Self::new(redactor, Box::new(std::io::stderr()))
    }

    /// Log to standard error through a redactor that can change while it runs.
    pub fn stderr_shared(redactor: SharedRedactor) -> Self {
        Self::shared(redactor, Box::new(std::io::stderr()))
    }

    pub fn info(&self, message: impl Display) {
        self.write("info", &message.to_string());
    }

    pub fn warn(&self, message: impl Display) {
        self.write("warn", &message.to_string());
    }

    pub fn error(&self, message: impl Display) {
        self.write("error", &message.to_string());
    }

    fn write(&self, level: &str, message: &str) {
        // Redact the whole message first (a private key spans several lines), then encode it, so
        // the result is always exactly one line.
        let msg = self.redactor.redact(message);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        let line = json!({ "ts": ts, "level": level, "msg": msg }).to_string();
        if let Ok(mut sink) = self.sink.lock() {
            // A failure to write a log line has nowhere better to be reported.
            let _ = writeln!(sink, "{line}");
        }
    }
}

/// Send panic messages through the logger, so a panic cannot print a secret unredacted to the
/// console (the default panic hook writes straight to standard error).
pub fn install_panic_hook(log: Arc<Logger>) {
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic with a non-text payload".to_owned());
        let place = info
            .location()
            .map_or_else(String::new, |l| format!(" at {}:{}", l.file(), l.line()));
        log.error(format!("panic{place}: {message}"));
    }));
}
