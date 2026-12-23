use std::io;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("could not {operation}")]
pub struct TerminalError {
    pub operation: Operation,
    pub source: io::Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Operation {
    #[display("read standard input")]
    ReadInput,
    #[display("send input to the attached process")]
    SendInput,
    #[display("write standard output")]
    WriteOutput,
    #[display("write standard error")]
    WriteError,
    #[display("read terminal size")]
    ReadSize,
    #[display("resize the pseudoterminal")]
    Resize,
    #[display("{_0}")]
    Control(&'static str),
}

impl Operation {
    pub(crate) fn failure(self, source: impl Into<io::Error>) -> TerminalError { TerminalError { operation: self, source: source.into() } }
}
