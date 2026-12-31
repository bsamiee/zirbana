use serde::Deserialize;
use serde_json::Value;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{at}` {reason}")]
pub struct DeclarationError {
    pub at: String,
    pub reason: String,
}

impl DeclarationError {
    pub(crate) fn new(at: impl Into<String>, reason: impl Into<String>) -> Self { Self { at: at.into(), reason: reason.into() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn decode<'schema, T: Deserialize<'schema>>(schema: &'schema Value) -> Result<T, DeclarationError> {
    serde_path_to_error::deserialize(schema).map_err(|source| DeclarationError::new(source.path().to_string(), source.inner().to_string()))
}
