use core::{error::Error, num::NonZero, time::Duration};
use std::io::{self, ErrorKind};
use std::{path::PathBuf, sync::Arc};

use russh::{ChannelOpenFailure, client::RemoteDisconnectInfo, keys::ssh_key::Fingerprint};
use zirbana_terminal::TerminalError;
use zirbana_terminal::process::{CommandError, is_closed};

use crate::endpoint::Endpoint;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum NoExitStatus {
    #[display("ended with no exit status")]
    Missing,
    #[display("was refused by the SSH server")]
    Refused,
    #[display("was refused an interactive terminal by the SSH server")]
    Terminal,
    #[display("ended by signal {_0}, which has no number here")]
    Signal(String),
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SshError {
    #[error("could not open an SSH connection to `{host}` port {port}")]
    Unreached { host: String, port: NonZero<u16>, source: io::Error },
    #[error("could not reach `{host}` through its jump host `{jump}`")]
    Jump { host: String, jump: String, source: Arc<Self> },
    #[error("the SSH handshake with `{host}` failed")]
    Handshake { host: String, source: Box<russh::Error> },
    #[error("`{host}` presented host key {presented}, which is not trusted{}", revoked.as_ref().map_or_else(String::new, |key| format!(" ({key} is revoked)")))]
    HostKey { host: String, presented: Box<Fingerprint>, revoked: Option<Box<Fingerprint>>, source: Option<Arc<dyn Error + Send + Sync>> },
    #[error("`{host}` refused login as `{user}`")]
    Login { host: String, user: String, partial: bool },
    #[error("no attempt to sign in was answered within {limit:?}")]
    LoginTimeout { limit: Duration },
    #[error("the SSH agent could not sign in to `{host}` as `{user}`")]
    Agent { host: String, user: String, source: Box<russh::AgentAuthError> },
    #[error("the SSH connection to `{host}` ended")]
    Disconnected { host: String, source: Arc<Self> },
    #[error("the SSH peer disconnected ({:?}): {}", .0.reason_code, .0.message)]
    PeerDisconnect(RemoteDisconnectInfo),
    #[error(transparent)]
    Ssh(Box<russh::Error>),
    #[error("SSH cannot send `{}`", found.escape_debug())]
    Argument { found: String },
    #[error("a command on `{host}` failed")]
    Command { host: String, source: CommandError },
    #[error("`{command}` on `{host}` {reason}{}{stderr}", if stderr.is_empty() { "" } else { ": " })]
    NoExitStatus {
        host: String,
        command: String,
        reason: NoExitStatus,
        stderr: String,
        #[source]
        source: Option<Box<Self>>,
    },
    #[error("terminal I/O with SSH on `{host}` failed")]
    ShellIo { host: String, source: TerminalError },
    #[error(
        "`{host}` opened no SSH {}: {}{}",
        target.as_ref().map_or_else(|| "session".to_owned(), |target| format!("channel to {target}")),
        reason.description(),
        if matches!((target, reason), (None, ChannelOpenFailure::ConnectFailed)) { ", which OpenSSH answers at `MaxSessions`" } else { "" }
    )]
    ChannelOpen { host: String, target: Option<Endpoint>, reason: ChannelOpenFailure },
    #[error("`{host}` refused the SSH forward at {address}")]
    Forward { host: String, address: Endpoint },
    #[error("no SSH algorithm of its kind is named `{name}`")]
    Algorithm { name: String },
    #[error("the SSH agent did not list its identities")]
    AgentIdentities { source: Box<russh::keys::Error> },
    #[error("the SSH agent holds {matching} identities that match, where a login takes one")]
    AgentIdentity { matching: usize },
    #[error("could not decode {subject}")]
    Decode { subject: String, source: Box<russh::keys::Error> },
    #[error("line {line} of `{}` can speak of this host and cannot be read. Correct or remove it", path.display())]
    KnownHostsLine { path: PathBuf, line: usize, source: Box<russh::keys::ssh_key::Error> },
}

impl From<russh::Error> for SshError {
    fn from(error: russh::Error) -> Self { Self::Ssh(Box::new(error)) }
}

impl From<io::Error> for SshError {
    fn from(error: io::Error) -> Self { error.downcast().unwrap_or_else(|error| russh::Error::from(error).into()) }
}

impl From<SshError> for io::Error {
    fn from(failure: SshError) -> Self { Self::new(failure.kind(), failure) }
}

impl SshError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::HostKey { .. } | Self::Login { .. } | Self::Agent { .. } => ErrorKind::PermissionDenied,
            Self::Unreached { .. } => ErrorKind::HostUnreachable,
            Self::LoginTimeout { .. } => ErrorKind::TimedOut,
            Self::Jump { source, .. } => source.kind(),
            Self::Disconnected { .. } | Self::NoExitStatus { reason: NoExitStatus::Missing, .. } => ErrorKind::ConnectionAborted,
            Self::Handshake { source, .. } | Self::Ssh(source) => match &**source {
                russh::Error::UnknownKey => ErrorKind::PermissionDenied,
                russh::Error::Disconnect => ErrorKind::ConnectionAborted,
                russh::Error::IO(broken) if is_closed(broken) => ErrorKind::ConnectionAborted,
                russh::Error::IO(error) => match error.kind() {
                    ErrorKind::HostUnreachable | ErrorKind::NetworkDown | ErrorKind::NetworkUnreachable | ErrorKind::TimedOut | ErrorKind::UnexpectedEof => ErrorKind::ConnectionAborted,
                    kind => kind,
                },
                _ => ErrorKind::Other,
            },
            Self::ChannelOpen { reason, .. } => match reason {
                ChannelOpenFailure::AdministrativelyProhibited => ErrorKind::PermissionDenied,
                ChannelOpenFailure::ConnectFailed => ErrorKind::ConnectionRefused,
                ChannelOpenFailure::ResourceShortage => ErrorKind::ResourceBusy,
                _ => ErrorKind::Other,
            },
            Self::AgentIdentity { .. } | Self::Algorithm { .. } | Self::Argument { .. } => ErrorKind::InvalidInput,
            Self::Decode { .. } | Self::KnownHostsLine { .. } => ErrorKind::InvalidData,
            Self::ShellIo { source, .. } => source.kind(),
            Self::PeerDisconnect(_) | Self::Command { .. } | Self::NoExitStatus { .. } | Self::Forward { .. } | Self::AgentIdentities { .. } => ErrorKind::Other,
        }
    }

    pub const fn is_login_refused(&self) -> bool { matches!(self, Self::Login { partial: false, .. }) }

    pub fn is_retryable(&self) -> bool {
        matches!(self.kind(), ErrorKind::ConnectionAborted | ErrorKind::ConnectionRefused | ErrorKind::HostUnreachable | ErrorKind::ResourceBusy | ErrorKind::TimedOut)
    }
}
