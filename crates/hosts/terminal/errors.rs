use std::io::{self, ErrorKind};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("could not {operation}")]
pub struct TerminalError {
    pub operation: &'static str,
    pub source: io::Error,
}

impl TerminalError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind { self.source.kind() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn during<Source: Into<io::Error>>(operation: &'static str) -> impl Fn(Source) -> TerminalError + Copy { move |source| TerminalError { operation, source: source.into() } }
