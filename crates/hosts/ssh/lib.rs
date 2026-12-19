#![feature(error_reporter, nonpoison_mutex, sync_nonpoison)]

use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::io;

use russh::Sig;
use russh::keys::ssh_key::Fingerprint;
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
pub enum Unforwarded {
    #[display("its SSH server needs `AllowTcpForwarding yes`")]
    Disallowed,
    #[display("another process of the machine holds it")]
    Held,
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
    #[error("`{host}` refused a remote forward of its loopback port {port}: {reason}")]
    Forward { host: String, port: u32, reason: Unforwarded },
    #[error("`{host}` reported an invalid bound TCP port {port}")]
    BoundPort { host: String, port: u32 },
    #[error("`{host}` opened no channel to `{address}`")]
    ChannelOpen { host: String, address: SocketAddr },
    #[error("could not listen locally for `{host}` loopback port {port}")]
    Listen { host: String, port: NonZero<u16>, source: io::Error },
    #[error("`{command}` on `{host}` exited {status}{}", fmt::from_fn(|said_out| if said.is_empty() { Ok(()) } else { write!(said_out, ": {said}") }))]
    Exited { host: String, command: String, status: u32, said: String },
    #[error("`{command}` on `{host}` ended by the signal {signal:?}")]
    Signalled { host: String, command: String, signal: Sig },
    #[error("`{command}` on `{host}` {reason}")]
    Unended { host: String, command: String, reason: Unended },
    #[error(transparent)]
    Command(#[from] shlex::QuoteError),
    #[error("could not {action} for the SSH session on `{host}`")]
    ShellIo { host: String, action: &'static str, source: io::Error },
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
            SshError::BoundPort { .. } => Self::Protocol,
            SshError::Unreached { .. }
            | SshError::Forward { host: _, port: _, reason: _ }
            | SshError::ChannelOpen { host: _, address: _ }
            | SshError::Listen { .. }
            | SshError::Exited { host: _, command: _, status: _, said: _ }
            | SshError::Signalled { host: _, command: _, signal: _ }
            | SshError::Unended { host: _, command: _, reason: _ }
            | SshError::ShellIo { .. }
            | SshError::Ssh(_) => Self::Unavailable,
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod connection;
mod exec;
mod forward;
mod shell;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use connection::{Connection, again, connected, public_key};
pub use exec::{CommandOutput, RAISED, STAGED, exec_stdio, ran, succeeded, written};
pub use forward::{Forward, LocalForward, direct, forwarded};
pub use russh::keys::PublicKey;
