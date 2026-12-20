#![feature(nonpoison_mutex, sync_nonpoison)]

pub mod console;
pub mod process;
pub mod pty;
pub mod streams;
pub mod tty;

// --- [ERRORS] --------------------------------------------------------------------------

use std::io::{self, ErrorKind};
use std::os::fd::RawFd;

use rustix::process::{Pid, Signal};

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TerminalError {
    #[error("could not open file descriptor {descriptor} for terminal I/O")]
    Descriptor {
        descriptor: RawFd,
        #[source]
        source: io::Error,
    },
    #[error("could not read terminal settings")]
    ReadSettings(#[source] io::Error),
    #[error("could not set terminal mode")]
    SetMode(#[source] io::Error),
    #[error("could not restore terminal settings")]
    Restore(#[source] io::Error),
    #[error("could not read terminal size")]
    ReadSize(#[source] io::Error),
    #[error("could not resize the pseudoterminal")]
    Resize(#[source] io::Error),
    #[error("could not subscribe to terminal events")]
    Events(#[source] io::Error),
    #[error("could not read standard input")]
    ReadInput(#[source] io::Error),
    #[error("could not send input to the attached process")]
    SendInput(#[source] io::Error),
    #[error("could not write standard output")]
    WriteOutput(#[source] io::Error),
    #[error("could not write standard error")]
    WriteError(#[source] io::Error),
    #[error("could not open a pseudoterminal")]
    OpenPty(#[source] io::Error),
    #[error("could not drain pseudoterminal output")]
    DrainPty(#[source] io::Error),
    #[error("could not forward {signal:?} to process {pid}")]
    ForwardSignal {
        pid: Pid,
        signal: Signal,
        #[source]
        source: io::Error,
    },
}

impl TerminalError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Descriptor { source, .. }
            | Self::ReadSettings(source)
            | Self::SetMode(source)
            | Self::Restore(source)
            | Self::ReadSize(source)
            | Self::Resize(source)
            | Self::Events(source)
            | Self::ReadInput(source)
            | Self::SendInput(source)
            | Self::WriteOutput(source)
            | Self::WriteError(source)
            | Self::OpenPty(source)
            | Self::DrainPty(source)
            | Self::ForwardSignal { source, .. } => source.kind(),
        }
    }
}
