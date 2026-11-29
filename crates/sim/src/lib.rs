//! The `sim` crate: what the workbench uses to measure without the real systems.
//!
//! - [`stub`]: an HTTP stand-in for an external dependency (S8.1).
//! - [`load`]: an open-loop load generator that sends only to allowlisted targets (S8.3).

pub mod load;
pub mod stub;
