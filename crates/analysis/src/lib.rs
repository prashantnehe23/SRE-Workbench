//! Code analysis. S4.2: structural extraction with tree-sitter (R3), for Go and JavaScript:
//! inbound handlers, outbound calls, timeouts, retries and what is done with errors. S5.2 and S6.2
//! add the criticality score and FMEA rules.

mod ast;
mod go;
mod js;
pub mod model;

pub use model::{
    Action, CallKind, ExtractError, Extraction, Handler, Handling, Language, Loc, OutboundCall,
    Retry, Timeout,
};

/// Extract the structure of one source file. The language comes from the file's extension.
pub fn extract(file: &str, source: &str) -> Result<Extraction, ExtractError> {
    match Language::from_path(file) {
        Some(Language::Go) => go::extract(file, source),
        Some(Language::JavaScript) => js::extract(file, source),
        None => Err(ExtractError::UnsupportedLanguage {
            file: file.to_owned(),
        }),
    }
}
