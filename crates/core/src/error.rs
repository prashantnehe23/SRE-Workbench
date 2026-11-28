use std::fmt;

/// A value failed validation. Always names the field so the error carries context.
#[derive(Debug, Clone, PartialEq)]
pub enum ValidationError {
    /// A required text value was empty or only whitespace.
    Empty { field: &'static str },
    /// A number was outside its allowed range (or not a finite number).
    OutOfRange {
        field: &'static str,
        value: f64,
        expected: &'static str,
    },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty { field } => write!(f, "`{field}` must not be empty"),
            Self::OutOfRange {
                field,
                value,
                expected,
            } => write!(f, "`{field}` is {value}, expected {expected}"),
        }
    }
}

impl std::error::Error for ValidationError {}
