//! Namespace names, queue names, and task-link prefixes use the same alphabet.

use crate::errors::{Error, Result};

pub(crate) fn is_valid(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
}

pub(crate) fn validate(kind: &'static str, name: &str) -> Result<()> {
    if is_valid(name) {
        return Ok(());
    }
    if name.is_empty() {
        return Err(Error::Parse(format!("{kind} name cannot be empty")));
    }
    Err(Error::Parse(format!(
        "{kind} '{name}' must contain only alphanumerics, '-', or '_'"
    )))
}
