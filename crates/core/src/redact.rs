//! Secret redaction (R12). Pure text processing, so it lives in `core`: no file, network or clock.
//!
//! Two layers:
//! - **Known secrets.** [`Redactor::with_secret`] removes the exact value of a configured key
//!   wherever it appears. This is the only way to catch a key with no recognisable shape.
//! - **Patterns.** Private-key blocks, well-known token formats, bearer and `Authorization`
//!   values, and `api_key=...` style assignments are removed even when nobody told the redactor
//!   about them, such as a secret found in a repository.
//!
//! Replacements are fixed markers such as `[REDACTED:api-key]` and contain no part of the secret.
//! Redaction is best effort for unknown secrets: a bare key with no prefix and no context cannot be
//! recognised, so keys the workbench knows about must be registered with `with_secret`.

use std::fmt;
use std::sync::OnceLock;

use regex::Regex;

/// Configured values shorter than this are ignored: removing every "abc" from a log would damage
/// it far more than it would protect anything. Real keys are much longer.
pub const MIN_SECRET_LEN: usize = 8;

const KNOWN: &str = "[REDACTED:secret]";

/// Text that has been through a [`Redactor`]. It can only be made by one, so a function that takes
/// `RedactedText` (such as the call that sends a prompt to a model) cannot be handed raw text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactedText(String);

impl RedactedText {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for RedactedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a secret sits in a piece of text. It holds no part of the secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecretSpan {
    pub start: usize,
    pub end: usize,
    /// `api-key`, `private-key`, `token` or `secret`.
    pub kind: &'static str,
}

struct Rule {
    pattern: Regex,
    replacement: &'static str,
}

/// Value of a secret-looking assignment: at least 8 characters, and not already a marker (so
/// redacting twice gives the same result).
const BARE_VALUE: &str = r#"[^\s"',;\[][^\s"',;]{7,}"#;

fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let key_names = r"[A-Za-z0-9_.\-]*(?:api[_\-]?key|secret|token|passw(?:or)?d|private[_\-]?key|credential)[A-Za-z0-9_.\-]*";
        let table: Vec<(String, &'static str)> = vec![
            // A private key block, terminated; the body may be raw or JSON-escaped (`\n`).
            (r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY[A-Z ]*-----.*?-----END [A-Z0-9 ]*PRIVATE KEY[A-Z ]*-----".into(), "[REDACTED:private-key]"),
            // One that was cut off (a truncated log line): the header and the lines that follow it
            // that look like key material (one unbroken token per line). Bounded, and it stops at
            // the first line that does not look like that, so the rest of a document survives.
            (r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY[A-Z ]*-----(?:(?:\\n|\r?\n)[A-Za-z0-9+/=_\-.*:]{4,}){0,100}".into(), "[REDACTED:private-key]"),
            (r"sk-[A-Za-z0-9_\-]{16,}".into(), "[REDACTED:api-key]"),
            (r"\bA(?:KIA|SIA)[0-9A-Z]{16}\b".into(), "[REDACTED:api-key]"),
            (r"\bgh[pousr]_[A-Za-z0-9]{30,}".into(), "[REDACTED:api-key]"),
            (r"\bxox[baprs]-[A-Za-z0-9\-]{10,}".into(), "[REDACTED:api-key]"),
            (r"\bAIza[0-9A-Za-z_\-]{30,}".into(), "[REDACTED:api-key]"),
            (r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}".into(), "[REDACTED:token]"),
            (r"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=\-]{16,}".into(), "${1}[REDACTED:token]"),
            (format!(r#"(?i)\b(authorization\s*[:=]\s*(?:(?:bearer|basic|token)\s+)?){BARE_VALUE}"#), "${1}[REDACTED:secret]"),
            // Credentials in a connection string: `scheme://user:password@host`.
            (r#"\b([A-Za-z][A-Za-z0-9+.\-]*://[^\s:/@"']+:)[^\s@/"']{3,}(@)"#.into(), "${1}[REDACTED:secret]${2}"),
            // Passwords are removed even when short, and an unquoted one to the end of the line,
            // because a password often has punctuation and is rarely 8 characters of key material.
            (r#"(?i)\b([A-Za-z0-9_.\-]*passw(?:or)?d[A-Za-z0-9_.\-]*"?\s*[:=]\s*)"[^"\n\[][^"\n]{2,}""#.into(), "${1}\"[REDACTED:secret]\""),
            (r#"(?i)\b([A-Za-z0-9_.\-]*passw(?:or)?d[A-Za-z0-9_.\-]*"?\s*[:=]\s*)'[^'\n\[][^'\n]{2,}'"#.into(), "${1}'[REDACTED:secret]'"),
            (r#"(?i)\b([A-Za-z0-9_.\-]*passw(?:or)?d[A-Za-z0-9_.\-]*"?\s*[:=]\s*)[^\r\n"'\[][^\r\n]{3,}"#.into(), "${1}[REDACTED:secret]"),
            // `name = "value"`, `name: 'value'`, `NAME=value`: the name stays, the value goes, and
            // quotes are kept so JSON and YAML stay valid.
            (format!(r#"(?i)\b({key_names}"?\s*[:=]\s*)"[^"\n\[][^"\n]{{7,}}""#), "${1}\"[REDACTED:secret]\""),
            (format!(r#"(?i)\b({key_names}"?\s*[:=]\s*)'[^'\n\[][^'\n]{{7,}}'"#), "${1}'[REDACTED:secret]'"),
            (format!(r#"(?i)\b({key_names}"?\s*[:=]\s*){BARE_VALUE}"#), "${1}[REDACTED:secret]"),
        ];
        table
            .into_iter()
            .map(|(pattern, replacement)| Rule {
                // The patterns above are literals; every test builds a `Redactor`, so a bad one
                // fails the build of the tests, never a user's run.
                #[allow(clippy::expect_used)]
                pattern: Regex::new(&pattern).expect("built-in redaction pattern is valid"),
                replacement,
            })
            .collect()
    })
}

/// Removes secrets from text before it is logged, returned by the API, or sent to a model.
#[derive(Clone)]
pub struct Redactor {
    exact: Vec<String>,
}

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print the secrets it holds.
        write!(f, "Redactor {{ known_secrets: {} }}", self.exact.len())
    }
}

impl Redactor {
    /// The built-in patterns, with no known secrets yet.
    pub fn standard() -> Self {
        Self { exact: Vec::new() }
    }

    /// Also remove this exact value wherever it appears. Surrounding whitespace is ignored, and a
    /// value shorter than [`MIN_SECRET_LEN`] is not registered.
    #[must_use]
    pub fn with_secret(mut self, secret: &str) -> Self {
        let secret = secret.trim();
        if secret.len() >= MIN_SECRET_LEN && !self.exact.iter().any(|s| s == secret) {
            self.exact.push(secret.to_owned());
            // Longest first, so a secret that contains another is removed whole.
            self.exact.sort_by_key(|s| std::cmp::Reverse(s.len()));
        }
        self
    }

    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for secret in &self.exact {
            out = out.replace(secret.as_str(), KNOWN);
        }
        for rule in rules() {
            out = rule
                .pattern
                .replace_all(&out, rule.replacement)
                .into_owned();
        }
        out
    }

    /// Where secrets are in `text`, without changing it: byte ranges and a short kind (`api-key`,
    /// `private-key`, `token`, `secret`). Every built-in pattern and every known secret is matched
    /// against the original text, so ranges may overlap. The secret itself is never returned (R12).
    pub fn locate(&self, text: &str) -> Vec<SecretSpan> {
        let mut spans = Vec::new();
        for secret in &self.exact {
            for (start, _) in text.match_indices(secret.as_str()) {
                spans.push(SecretSpan {
                    start,
                    end: start + secret.len(),
                    kind: "secret",
                });
            }
        }
        for rule in rules() {
            let kind = rule
                .replacement
                .split("[REDACTED:")
                .nth(1)
                .and_then(|r| r.split(']').next())
                .unwrap_or("secret");
            for m in rule.pattern.find_iter(text) {
                spans.push(SecretSpan {
                    start: m.start(),
                    end: m.end(),
                    kind: match kind {
                        "private-key" => "private-key",
                        "api-key" => "api-key",
                        "token" => "token",
                        _ => "secret",
                    },
                });
            }
        }
        spans.sort_by_key(|s| (s.start, s.end));
        spans
    }

    /// Redact text destined for a model. The result is the only kind of text a model call accepts.
    pub fn redact_text(&self, text: &str) -> RedactedText {
        RedactedText(self.redact(text))
    }
}
