use std::io;
use std::os::fd::RawFd;

use rustix::process::{Pid, Signal};

#[derive(Debug, thiserror::Error)]
#[error("could not {operation}")]
pub struct TerminalError {
    pub operation: Operation,
    pub source: io::Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[non_exhaustive]
pub enum Operation {
    #[display("open file descriptor {_0} for terminal I/O")]
    OpenDescriptor(RawFd),
    #[display("read terminal settings")]
    ReadSettings,
    #[display("set terminal mode")]
    SetMode,
    #[display("restore terminal settings")]
    RestoreSettings,
    #[display("read terminal size")]
    ReadSize,
    #[display("resize the pseudoterminal")]
    Resize,
    #[display("listen for signals")]
    Listen,
    #[display("read standard input")]
    ReadInput,
    #[display("send input to the attached process")]
    SendInput,
    #[display("write standard output")]
    WriteOutput,
    #[display("write standard error")]
    WriteError,
    #[display("open a pseudoterminal")]
    OpenPty,
    #[display("drain pseudoterminal output")]
    DrainPty,
    #[display("run the command")]
    Run,
    #[display("detach the process from its terminal")]
    Detach,
    #[display("raise the open-file limit")]
    RaiseFileLimit,
    #[display("forward {signal:?} to process {pid}")]
    ForwardSignal { pid: Pid, signal: Signal },
}

impl Operation {
    pub(crate) fn failure(self, source: impl Into<io::Error>) -> TerminalError { TerminalError { operation: self, source: source.into() } }
}
