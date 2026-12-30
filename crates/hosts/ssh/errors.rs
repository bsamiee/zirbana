use core::{net::SocketAddr, num::NonZero, time::Duration};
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
    HostKey { host: String, presented: Box<Fingerprint>, revoked: Option<Box<Fingerprint>>, source: Option<Box<russh::keys::ssh_key::Error>> },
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
    #[error("`{host}` opened no SSH session: {}{}", reason.description(), if matches!(reason, ChannelOpenFailure::ConnectFailed) { ", which OpenSSH answers at `MaxSessions`" } else { "" })]
    Session { host: String, reason: ChannelOpenFailure },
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
    #[error("`{host}` opened no SSH channel to {address}: {}", reason.description())]
    ChannelOpen { host: String, address: Endpoint, reason: ChannelOpenFailure },
    #[error("could not listen locally at {address} for SSH on `{host}`")]
    Listen { host: String, address: SocketAddr, source: io::Error },
    #[error("`{host}` refused the SSH forward at {address}")]
    Forward { host: String, address: Endpoint },
    #[error("no SSH algorithm of its kind is named `{name}`")]
    Algorithm { name: String },
    #[error("the SSH agent did not list its identities")]
    AgentIdentities { source: Box<russh::keys::Error> },
    #[error("the SSH agent holds {matching} identities that match, where a login takes one")]
    AgentIdentity { matching: usize },
    #[error("could not decode the private SSH key")]
    PrivateKey { source: Box<russh::keys::Error> },
    #[error("`{text}` is no SSH public key")]
    PublicKey { text: String, source: Box<russh::keys::ssh_key::Error> },
    #[error("could not decode the SSH certificate")]
    Certificate { source: Box<russh::keys::ssh_key::Error> },
    #[error("could not read known hosts from `{}`", path.display())]
    KnownHosts { path: PathBuf, source: io::Error },
    #[error("line {line} of `{}` can speak of this host and cannot be read. Correct or remove it", path.display())]
    KnownHostsLine { path: PathBuf, line: usize, source: Box<russh::keys::ssh_key::Error> },
}

impl From<russh::Error> for SshError {
    fn from(error: russh::Error) -> Self { Self::Ssh(Box::new(error)) }
}

impl From<io::Error> for SshError {
    fn from(error: io::Error) -> Self { error.downcast().unwrap_or_else(|error| russh::Error::from(error).into()) }
}

impl SshError {
    #[must_use]
    pub fn is_transport_loss(&self) -> bool {
        match self {
            Self::Disconnected { .. } | Self::NoExitStatus { source: Some(_), .. } => true,
            Self::Handshake { source, .. } | Self::Ssh(source) => is_broken(source),
            _ => false,
        }
    }

    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::HostKey { .. } | Self::Login { .. } | Self::Agent { .. } => ErrorKind::PermissionDenied,
            Self::Handshake { source, .. } if matches!(**source, russh::Error::UnknownKey) => ErrorKind::PermissionDenied,
            Self::Unreached { .. } => ErrorKind::HostUnreachable,
            Self::LoginTimeout { .. } => ErrorKind::TimedOut,
            Self::Jump { source, .. } => source.kind(),
            Self::Session { reason, .. } | Self::ChannelOpen { reason, .. } => match reason {
                ChannelOpenFailure::AdministrativelyProhibited => ErrorKind::PermissionDenied,
                ChannelOpenFailure::ConnectFailed => ErrorKind::ConnectionRefused,
                ChannelOpenFailure::ResourceShortage => ErrorKind::ResourceBusy,
                _ => ErrorKind::Other,
            },
            Self::AgentIdentity { .. } | Self::Algorithm { .. } | Self::Argument { .. } => ErrorKind::InvalidInput,
            Self::Certificate { .. } | Self::KnownHostsLine { .. } | Self::PrivateKey { .. } | Self::PublicKey { .. } => ErrorKind::InvalidData,
            Self::KnownHosts { source, .. } | Self::Listen { source, .. } => source.kind(),
            Self::ShellIo { source, .. } => source.source.kind(),
            error if error.is_transport_loss() => ErrorKind::ConnectionAborted,
            Self::Handshake { .. }
            | Self::Disconnected { .. }
            | Self::PeerDisconnect(_)
            | Self::Ssh(_)
            | Self::Command { .. }
            | Self::NoExitStatus { .. }
            | Self::Forward { .. }
            | Self::AgentIdentities { .. } => ErrorKind::Other,
        }
    }

    #[must_use]
    pub const fn is_login_refused(&self) -> bool { matches!(self, Self::Login { partial: false, .. }) }

    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::LoginTimeout { .. } | Self::Unreached { .. } | Self::NoExitStatus { reason: NoExitStatus::Missing, .. } => true,
            Self::Jump { source, .. } => source.is_retryable(),
            Self::Session { reason, .. } | Self::ChannelOpen { reason, .. } => matches!(reason, ChannelOpenFailure::ConnectFailed | ChannelOpenFailure::ResourceShortage),
            error => error.is_transport_loss(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_broken(error: &russh::Error) -> bool {
    match error {
        russh::Error::Disconnect => true,
        russh::Error::IO(error) =>
            is_closed(error) || matches!(error.kind(), ErrorKind::HostUnreachable | ErrorKind::NetworkDown | ErrorKind::NetworkUnreachable | ErrorKind::TimedOut | ErrorKind::UnexpectedEof),
        _ => false,
    }
}
