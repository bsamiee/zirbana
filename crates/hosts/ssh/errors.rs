use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use russh::client::RemoteDisconnectInfo;
use russh::keys::ssh_key::Fingerprint;
use russh::{ChannelOpenFailure, Disconnect, Sig};
use sysexits::ExitCode;

use crate::forward::Target;

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unended {
    #[display("ended with no exit status")]
    Statusless,
    #[display("was refused by the SSH server")]
    Refused,
    #[display("was refused an interactive terminal by the SSH server")]
    Terminal,
}

#[derive(Clone, Debug)]
pub struct SignalExit {
    pub signal: Sig,
    pub core_dumped: bool,
    pub message: String,
    pub language: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SshError {
    #[error("`{host}` presented host key {presented}, expected {kept}")]
    HostKey { host: String, kept: Box<Fingerprint>, presented: Box<Fingerprint> },
    #[error("`{host}` presented a certificate outside its declared SSH identity")]
    CertificateIdentity { host: String },
    #[error("`{host}` presented an invalid SSH host certificate")]
    HostCertificate { host: String, source: Box<russh::keys::ssh_key::Error> },
    #[error("`{host}` refused login as `{user}`")]
    Login { host: String, user: String, remaining: russh::MethodSet, partial: bool },
    #[error("the SSH agent could not sign in to `{host}` as `{user}`")]
    Agent { host: String, user: String, source: Box<russh::AgentAuthError> },
    #[error("could not reach SSH on `{host}` port {port}")]
    Unreached { host: String, port: NonZero<u16>, source: io::Error },
    #[error("SSH on `{host}` port {port} did not open before its deadline")]
    ConnectionTimeout { host: String, port: NonZero<u16>, source: tokio::time::error::Elapsed },
    #[error("could not decode the private SSH key")]
    PrivateKey { source: Box<russh::keys::Error> },
    #[error("`{host}` presented no SSH host key")]
    Unidentified { host: String },
    #[error("SSH on `{host}` uses a caller-provided transport and needs a new stream")]
    ExternalTransport { host: String },
    #[error("`{host}` refused the SSH forward at {address}")]
    Forward { host: String, address: SocketAddr },
    #[error("`{host}` reported an invalid bound port {port} for {address}")]
    BoundPort { host: String, address: SocketAddr, port: u32 },
    #[error("`{host}` opened no SSH channel to {address}: {}", reason.description())]
    ChannelOpen { host: String, address: Target, reason: ChannelOpenFailure },
    #[error("SSH stream-local destination requires a UTF-8 path: {}", path.display())]
    StreamPath { path: PathBuf },
    #[error("could not listen locally at {address} for SSH on `{host}`")]
    Listen { host: String, address: SocketAddr, source: io::Error },
    #[error("SSH forward at {address} for `{host}` lost its owner")]
    ForwardTask {
        host: String,
        address: SocketAddr,
        #[source]
        source: tokio::task::JoinError,
    },
    #[error("`{command}` on `{host}` reported exit status {status} outside the platform range")]
    ExitRange { host: String, command: String, status: u32 },
    #[error("`{command}` on `{host}` exited {status}{}", diagnostic(said))]
    Exited { host: String, command: String, status: u32, said: String },
    #[error("`{command}` on `{host}` ended by signal {:?}{}", .exit.signal, diagnostic(if said.is_empty() { &exit.message } else { said }))]
    Signalled { host: String, command: String, exit: Box<SignalExit>, said: String },
    #[error("`{command}` on `{host}` {reason}{}", diagnostic(said))]
    Unended {
        host: String,
        command: String,
        reason: Unended,
        said: String,
        #[source]
        source: Option<Arc<Self>>,
    },
    #[error(transparent)]
    Command(#[from] shlex::QuoteError),
    #[error("an executable is required for SSH command execution")]
    EmptyCommand,
    #[error("`{host}` already has an entry at {}", path.display())]
    FileExists { host: String, path: PathBuf },
    #[error("`{host}` received fewer or more than {expected} bytes for {}", path.display())]
    FileLength { host: String, path: PathBuf, expected: usize },
    #[error("`{host}` published {} with a directory cleanup or sync error{}", path.display(), diagnostic(said))]
    FileSync { host: String, path: PathBuf, said: String },
    #[error("could not stream input to `{command}` on `{host}`")]
    Input { host: String, command: String, source: io::Error },
    #[cfg(feature = "terminal")]
    #[error("terminal I/O with SSH on `{host}` failed: {source}")]
    ShellIo { host: String, source: zirbana_terminal::TerminalError },
    #[error("SSH on `{host}` could not {operation}: {source}")]
    Transport { host: String, operation: &'static str, source: Box<russh::Error> },
    #[error("SSH on `{host}` ended while trying to {operation}: {source}")]
    Disconnected { host: String, operation: &'static str, source: Arc<Self> },
    #[error("the SSH peer disconnected ({:?}): {}", .0.reason_code, .0.message)]
    PeerDisconnect(RemoteDisconnectInfo),
    #[error(transparent)]
    Ssh(Box<russh::Error>),
}

fn diagnostic(said: &str) -> impl fmt::Display {
    fmt::from_fn(move |out| match said {
        "" => Ok(()),
        _ => write!(out, ": {said}"),
    })
}

impl From<russh::Error> for SshError {
    fn from(value: russh::Error) -> Self { Self::Ssh(Box::new(value)) }
}

impl SshError {
    #[must_use]
    pub fn is_transport_loss(&self) -> bool {
        match self {
            Self::ConnectionTimeout { .. } => true,
            Self::PeerDisconnect(info) => matches!(info.reason_code, Disconnect::ConnectionLost | Disconnect::ByApplication | Disconnect::TooManyConnections),
            Self::Disconnected { source, .. } | Self::Unended { source: Some(source), .. } => source.is_transport_loss(),
            Self::Transport { source, .. } | Self::Ssh(source) => transport_loss(source),
            _ => false,
        }
    }

    #[must_use]
    pub fn is_boot_transient(&self) -> bool { self.is_transport_loss() || matches!(self, Self::Unreached { .. } | Self::Unended { reason: Unended::Statusless, source: None, .. }) }

    #[must_use]
    pub fn is_resource_shortage(&self) -> bool {
        match self {
            Self::ChannelOpen { reason, .. } => matches!(reason, ChannelOpenFailure::ResourceShortage),
            Self::Transport { source, .. } | Self::Ssh(source) => matches!(source.as_ref(), russh::Error::ChannelOpenFailure(ChannelOpenFailure::ResourceShortage)),
            _ => false,
        }
    }
}

pub(crate) fn transport_loss(source: &russh::Error) -> bool {
    use io::ErrorKind;
    match source {
        russh::Error::Disconnect | russh::Error::SendError | russh::Error::HUP | russh::Error::KeepaliveTimeout | russh::Error::InactivityTimeout | russh::Error::ConnectionTimeout => true,
        russh::Error::IO(source) => matches!(
            source.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::ConnectionRefused
                | ErrorKind::NetworkDown
                | ErrorKind::HostUnreachable
                | ErrorKind::NetworkUnreachable
                | ErrorKind::NotConnected
                | ErrorKind::BrokenPipe
                | ErrorKind::TimedOut
                | ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

impl From<&SshError> for ExitCode {
    fn from(value: &SshError) -> Self {
        match value {
            SshError::HostKey { .. } | SshError::HostCertificate { .. } | SshError::CertificateIdentity { .. } | SshError::Login { .. } | SshError::Unidentified { .. } => Self::NoPerm,
            SshError::PrivateKey { .. } | SshError::ExternalTransport { .. } => Self::Config,
            SshError::Command(_) | SshError::EmptyCommand | SshError::StreamPath { .. } => Self::Usage,
            #[cfg(feature = "terminal")]
            SshError::ShellIo { source, .. } => source.kind().into(),
            SshError::BoundPort { .. } | SshError::ExitRange { .. } | SshError::FileLength { .. } => Self::Protocol,
            _ => Self::Unavailable,
        }
    }
}
