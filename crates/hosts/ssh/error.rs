use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::io;

use russh::keys::ssh_key::Fingerprint;
use russh::{ChannelOpenFailure, Sig};
use sysexits::ExitCode;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unended {
    #[display("ended with no exit status")]
    Statusless,
    #[display("was refused by the SSH server")]
    Refused,
    #[display("was refused an interactive terminal by the SSH server")]
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum TerminalOperation {
    #[display("read terminal settings")]
    Open,
    #[display("read terminal size")]
    Size,
    #[display("set terminal raw mode")]
    Raw,
    #[display("read changed terminal size")]
    Resize,
    #[display("read standard input")]
    Input,
    #[display("write standard output")]
    Output,
    #[display("write standard error")]
    Errors,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum SshError {
    #[error("`{host}` presented the host key {presented}, where the store keeps {kept}")]
    HostKey { host: String, kept: Box<Fingerprint>, presented: Box<Fingerprint> },
    #[error("`{host}` refused `{user}` by the key the secret store holds for it")]
    Login { host: String, user: String },
    #[error("`{host}` took no TCP connection to SSH port {port}")]
    Unreached { host: String, port: NonZero<u16>, source: io::Error },
    #[error("the private SSH key for `{user}` on `{host}` could not be read")]
    PrivateKey { host: String, user: String, source: Box<russh::keys::Error> },
    #[error("`{host}` presented no SSH host key")]
    Unidentified { host: String },
    #[error("`{host}` refused an SSH loopback forward{}", fmt::from_fn(|out| port.map_or(Ok(()), |port| write!(out, " on port {port}"))))]
    Forward { host: String, port: Option<NonZero<u16>> },
    #[error("`{host}` reported an invalid bound TCP port {port}")]
    BoundPort { host: String, port: u32 },
    #[error("`{host}` opened no channel to `{address}`: {}", reason.description())]
    ChannelOpen { host: String, address: SocketAddr, reason: ChannelOpenFailure },
    #[error("could not listen locally for `{host}` address {address}")]
    Listen { host: String, address: SocketAddr, source: io::Error },
    #[error("`{command}` on `{host}` reported exit status {status} outside the platform range")]
    ExitRange { host: String, command: String, status: u32 },
    #[error("`{command}` on `{host}` exited {status}{}", fmt::from_fn(|said_out| if said.is_empty() { Ok(()) } else { write!(said_out, ": {said}") }))]
    Exited { host: String, command: String, status: u32, said: String },
    #[error("`{command}` on `{host}` ended by the signal {signal:?} {said}")]
    Signalled { host: String, command: String, signal: Sig, said: String },
    #[error("`{command}` on `{host}` {reason} {said}")]
    Unended { host: String, command: String, reason: Unended, said: String },
    #[error(transparent)]
    Command(#[from] shlex::QuoteError),
    #[error("could not {operation} for the SSH session on `{host}`")]
    ShellIo { host: String, operation: TerminalOperation, source: io::Error },
    #[error("an SSH connection failed")]
    Ssh(#[source] Box<russh::Error>),
}

impl From<russh::Error> for SshError {
    fn from(value: russh::Error) -> Self { Self::Ssh(Box::new(value)) }
}

impl From<&SshError> for ExitCode {
    fn from(value: &SshError) -> Self {
        match value {
            SshError::HostKey { .. } | SshError::Login { .. } | SshError::Unidentified { .. } => Self::NoPerm,
            SshError::PrivateKey { .. } => Self::Config,
            SshError::Command(_) => Self::Usage,
            SshError::BoundPort { .. } | SshError::ExitRange { .. } => Self::Protocol,
            SshError::Unreached { .. }
            | SshError::Forward { .. }
            | SshError::ChannelOpen { .. }
            | SshError::Listen { .. }
            | SshError::Exited { host: _, command: _, status: _, said: _ }
            | SshError::Signalled { .. }
            | SshError::Unended { .. }
            | SshError::ShellIo { .. }
            | SshError::Ssh(_) => Self::Unavailable,
        }
    }
}
