//! One redactor that can change while the server runs (R12).
//!
//! Keys typed into Settings arrive after the server has started, so a redactor built at startup
//! cannot know them. The API response layer, the logger and the settings service all hold the same
//! [`SharedRedactor`]; Settings replaces what it holds whenever a key is added or removed, so every
//! response body and every log line is checked against the keys in use right now.

use std::sync::{Arc, RwLock};

use sre_core::redact::Redactor;

#[derive(Clone)]
pub struct SharedRedactor(Arc<RwLock<Arc<Redactor>>>);

impl SharedRedactor {
    pub fn new(initial: Redactor) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(initial))))
    }

    /// The redactor as it stands now.
    pub fn get(&self) -> Arc<Redactor> {
        match self.0.read() {
            Ok(r) => r.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Replace it. Later calls to [`SharedRedactor::get`] see the new one.
    pub fn set(&self, redactor: Redactor) {
        let fresh = Arc::new(redactor);
        match self.0.write() {
            Ok(mut r) => *r = fresh,
            Err(poisoned) => *poisoned.into_inner() = fresh,
        }
    }

    pub fn redact(&self, text: &str) -> String {
        self.get().redact(text)
    }
}
