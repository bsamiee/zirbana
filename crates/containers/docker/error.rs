use core::fmt;
use core::net::AddrParseError;
use core::num::{NonZero, ParseIntError};
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::ExitStatus;

use bollard::errors::Error;
use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::NEVec;
use shlex::QuoteError;
use sysexits::ExitCode;
use zirbana_document::error::Refusal;

use crate::access::GROUP;
use crate::endpoint::{allocated, outdated, transport_error};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display, derive_more::Error)]
pub enum Unready {
    #[display("it exited before its probe passed")]
    Exited,
    #[display("Docker reports that it ran out of memory")]
    OutOfMemory,
    #[display("Docker reports it is paused")]
    Paused,
    #[display("no readiness probe completed before the deadline")]
    Unprobed,
    #[display("`{command}` last exited {status}{}", fmt::from_fn(|formatter| said.iter().filter(|said| !said.is_empty()).try_for_each(|said| write!(formatter, ": {said}"))))]
    Failed { command: String, status: i64, said: Option<String> },
    #[display("one or more published ports did not answer before the deadline")]
    Unforwarded,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum At {
    #[display("here")]
    Here,
    #[display("in a container of `{_0}`")]
    Container(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Held {
    pub name: String,
    pub holder: Holder,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Holder {
    Container(Option<String>),
    Network(Option<String>),
    Endpoint(String),
    ForeignAttachment(String),
    Bridge(NEVec<crate::network::Drift>),
    Volume,
    VolumeAttachment(String),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum GroupRefusal {
    #[error("group `{GROUP}` does not list user `{user}`: `sudo usermod -aG {GROUP} {user}` adds it")]
    Unlisted { user: String },
    #[error("this process already holds group `{GROUP}`, so running it again under `sg {GROUP}` reaches Docker no further")]
    Grouped,
    #[error("system group record for `{GROUP}` has an invalid ID")]
    Group(#[from] ParseIntError),
    #[error("a word of the command run again under `sg {GROUP}` holds a NUL byte, which no word of a shell holds")]
    Nul(#[from] QuoteError),
}

#[derive(Debug, thiserror::Error)]
pub enum DockerError {
    #[error(transparent)]
    Docker(Error),
    #[error("Docker does not support Engine API {}", bollard::API_DEFAULT_VERSION)]
    Outdated { source: Error },
    #[error("Docker could not publish host port {port} because it is already allocated")]
    Allocated { port: NonZero<u16>, source: Error },
    #[error("Docker returned no required value for `{subject}`")]
    Unanswered { subject: String },
    #[error("Docker endpoint `{host}` does not select a local Unix socket")]
    UnsupportedEndpoint { host: String },
    #[error("Docker operation on `{subject}` timed out")]
    TimedOut { subject: String, source: tokio::time::error::Elapsed },
    #[error("Docker could not wait for container `{container}`")]
    WaitFailed { container: String, source: Error },
    #[error("Docker output from `{container}` exceeded {limit} bytes")]
    OutputLimit { container: String, limit: usize },
    #[error("Docker container `{name}` has no notify readiness transport")]
    UnsupportedReadiness { name: String },
    #[error("Docker changes have a dependency cycle among {resources:?}")]
    DependencyCycle { resources: Vec<crate::rollout::Resource> },
    #[error("Docker readiness receipt for `{name}` cannot be decoded")]
    ReadinessRecord { name: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("Docker archive path `{path}` does not name a regular-file destination")]
    InvalidContainerPath { path: String },
    #[error("network namespace of `{container}` is shared and cannot attribute inbound activity")]
    ActivityScope { container: String },
    #[error("network namespace of `{container}` did not report a TCP socket table this engine can read")]
    SocketObservation { container: String },
    #[error("Docker still reports `{subject}` after removal")]
    Present { subject: String },
    #[error("`{project}` has no fixture session owner")]
    UnscopedFixture { project: String },
    #[error("Docker cannot retain `{name}` alongside its replacement during cutover")]
    Unretainable { name: String },
    #[error("staging `{name}` would overwrite `{path}` in its predecessor's storage")]
    SharedUpload { name: String, path: &'static str },
    #[error("Docker's archive of `{path}` in `{container}` holds no file")]
    Unarchived { container: String, path: String },
    #[error("Docker published a port of `{container}` that is no number")]
    Ported { container: String, source: ParseIntError },
    #[error("Docker published a port of `{container}` at an invalid address")]
    ForwardAddress { container: String, source: AddrParseError },
    #[error("user id {uid} of this process names no user in the system account database")]
    Nameless { uid: u32 },
    #[error("could not reach `{}`", socket.display())]
    Unreached { socket: PathBuf, source: io::Error },
    #[error("no Docker daemon answers `{}`", socket.display())]
    Stopped { socket: PathBuf },
    #[error("`{}` refuses this process", socket.display())]
    Denied { socket: PathBuf, source: GroupRefusal },
    #[error("Docker container `{name}` is not ready: {reason}")]
    Unready { name: String, reason: Unready },
    #[error("`{command}` could not run")]
    Unrun { command: String, source: io::Error },
    #[error(fmt = exited)]
    Exited { at: At, command: String, status: i64, said: String },
    #[error("`{command}` {at} ended by the signal {signal}")]
    Signalled { at: At, command: String, signal: String },
    #[error("`{}` holds no record this engine reads", file.display())]
    Unread { file: PathBuf, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{url}` answered bytes of SHA-256 {}, where the engine pins {}", hex::encode(.found), hex::encode(.pinned))]
    Mismatch { url: &'static str, pinned: [u8; 32], found: [u8; 32] },
    #[error("`{url}` holds no `{member}`")]
    Unpacked { url: &'static str, member: &'static str },
    #[error("`{url}` got no whole answer")]
    Sent { url: &'static str, source: reqwest::Error },
    #[error("the HTTPS client could not start")]
    Client(#[source] reqwest::Error),
    #[error(fmt = answered)]
    Answered { url: &'static str, status: StatusCode, body: String },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error("home `{}` is {bytes} bytes, past the {longest} bytes Lima's guest sockets under `~/.zirbana/lima` allow", home.display())]
    Home { home: PathBuf, bytes: usize, longest: usize },
    #[error("Lima listed the engine's guest in a form the engine cannot read")]
    Listed(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("Lima instance `{}` has no runner at `{}`", instance.display(), runner.display())]
    GuestRunner { instance: PathBuf, runner: PathBuf },
    #[error("the managed Lima guest is available on macOS only")]
    GuestPlatform,
    #[error("Lima is still installing guest `{instance}`")]
    GuestInstalling { instance: &'static str },
    #[error("Lima edit failed; restarting the guest failed: {}", reported(restore.as_ref()))]
    GuestRecovery {
        #[source]
        failure: Box<Self>,
        restore: Box<Self>,
    },
    #[error("cleanup also failed: {}", reported(cleanup.as_ref()))]
    Cleanup {
        #[source]
        failure: Box<Self>,
        cleanup: Box<Self>,
    },
    #[error(fmt = holders)]
    Held(NEVec<Held>),
    #[error("Docker's `/version` answered no `Os` and `Arch`, the platform each pull and build names")]
    Platformless,
    #[error("Docker names a gateway of its network `bridge` that is no IP address")]
    Gateway(#[source] AddrParseError),
    #[error("Docker names `{address}` among the networks of `{container}`, which is no IP address and prefix")]
    Addressed { container: String, address: String, source: ipnet::AddrParseError },
    #[error("the connection counter of `{container}`'s network namespace answered no nftables listing this engine reads: {said}")]
    Counted { container: String, said: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("a container's configuration holds a value canonical JSON cannot write, so it has no hash")]
    Hash(#[from] serde_json::Error),
    #[error("the time an expiring container states is refused: {0}")]
    Time(Box<Refusal>),
    #[error("a container's deadline falls past the last instant a timestamp holds")]
    Instant(#[from] jiff::Error),
    #[error("the deadline for `{subject}` moved to {deadline} during cleanup")]
    DeadlineMoved { subject: String, deadline: jiff::Timestamp },
    #[error("`{}` is no UTF-8, where a supervisor's file holds each path as text", path.display())]
    NonUtf8Path { path: PathBuf },
    #[error("`{}` names a folder Docker's search path cannot hold", path.display())]
    InvalidSearchPath { path: PathBuf, source: std::env::JoinPathsError },
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("the store keeps no loopback port for {}", ports.iter().format(", "))]
    Unported { ports: NEVec<zirbana_document::catalog::InstancePort> },
}

impl DockerError {
    pub(crate) fn cleaned<T>(result: Result<T, Self>, cleanup: Result<(), Self>) -> Result<T, Self> {
        match (result, cleanup) {
            (Err(failure), Err(cleanup)) => Err(Self::Cleanup { failure: Box::new(failure), cleanup: Box::new(cleanup) }),
            (result, cleanup) => result.and_then(|value| cleanup.map(|()| value)),
        }
    }

    pub(crate) fn ended(command: String, status: ExitStatus, said: &[u8]) -> Self {
        match (status.code(), status.signal()) {
            (Some(code), _) => Self::Exited { at: At::Here, command, status: i64::from(code), said: String::from_utf8_lossy(said).into_owned() },
            (None, signal) => Self::Signalled { at: At::Here, command, signal: signal.map_or_else(|| status.to_string(), |number| number.to_string()) },
        }
    }
}

impl From<Error> for DockerError {
    fn from(value: Error) -> Self {
        match value {
            Error::DockerResponseServerError { status_code, message } if outdated(status_code, &message) => Self::Outdated { source: Error::DockerResponseServerError { status_code, message } },
            Error::DockerResponseServerError { status_code, message } if let Some(port) = allocated(status_code, &message) =>
                Self::Allocated { port, source: Error::DockerResponseServerError { status_code, message } },
            Error::IOError { err } => match err.downcast::<Self>().map_err(io::Error::downcast::<zirbana_ssh::SshError>) {
                Ok(carried) => carried,
                Err(Ok(carried)) => Self::Ssh(carried),
                Err(Err(other)) => transport_error(&other).unwrap_or(Self::Docker(Error::IOError { err: other })),
            },
            Error::HyperResponseError { err } => transport_error(&err).unwrap_or(Self::Docker(Error::HyperResponseError { err })),
            unread => Self::Docker(unread),
        }
    }
}

impl From<DockerError> for NEVec<DockerError> {
    fn from(value: DockerError) -> Self { Self::new(value) }
}

impl From<&DockerError> for ExitCode {
    fn from(value: &DockerError) -> Self {
        match value {
            DockerError::Sent { source, .. } if source.is_builder() => Self::Software,
            DockerError::Sent { source, .. } if source.is_timeout() => Self::TempFail,
            DockerError::Docker(Error::DockerContextNotFoundError { .. })
            | DockerError::GuestPlatform
            | DockerError::UnsupportedEndpoint { .. }
            | DockerError::UnsupportedReadiness { .. }
            | DockerError::DependencyCycle { .. }
            | DockerError::ActivityScope { .. }
            | DockerError::Home { home: _, bytes: _, longest: _ }
            | DockerError::InvalidSearchPath { path: _, source: _ }
            | DockerError::Unretainable { name: _ }
            | DockerError::SharedUpload { name: _, path: _ }
            | DockerError::UnscopedFixture { project: _ } => Self::Config,
            DockerError::Client(_) | DockerError::Hash(_) | DockerError::Denied { socket: _, source: GroupRefusal::Nul(_) } => Self::Software,
            DockerError::Exited { at: At::Container(_), command: _, status: _, said: _ }
            | DockerError::Unread { file: _, source: _ }
            | DockerError::Time(_)
            | DockerError::Instant(_)
            | DockerError::NonUtf8Path { path: _ }
            | DockerError::Refused(_)
            | DockerError::Unported { ports: _ } => Self::DataErr,
            DockerError::Allocated { port: _, source: _ }
            | DockerError::Docker(Error::RequestTimeoutError)
            | DockerError::GuestInstalling { .. }
            | DockerError::DeadlineMoved { subject: _, deadline: _ }
            | DockerError::TimedOut { .. } => Self::TempFail,
            DockerError::Docker(_)
            | DockerError::WaitFailed { .. }
            | DockerError::Present { subject: _ }
            | DockerError::Outdated { source: _ }
            | DockerError::Stopped { socket: _ }
            | DockerError::Unready { name: _, reason: _ }
            | DockerError::Exited { at: At::Here, command: _, status: _, said: _ }
            | DockerError::Signalled { at: _, command: _, signal: _ }
            | DockerError::Sent { .. }
            | DockerError::Answered { .. }
            | DockerError::Mismatch { url: _, pinned: _, found: _ }
            | DockerError::Unpacked { url: _, member: _ }
            | DockerError::GuestRunner { instance: _, runner: _ } => Self::Unavailable,
            DockerError::Unanswered { subject: _ }
            | DockerError::SocketObservation { .. }
            | DockerError::ReadinessRecord { .. }
            | DockerError::OutputLimit { .. }
            | DockerError::InvalidContainerPath { .. }
            | DockerError::Unarchived { container: _, path: _ }
            | DockerError::Ported { container: _, source: _ }
            | DockerError::ForwardAddress { container: _, source: _ }
            | DockerError::Listed(_)
            | DockerError::Platformless
            | DockerError::Addressed { container: _, address: _, source: _ }
            | DockerError::Counted { container: _, said: _, source: _ }
            | DockerError::Gateway(_) => Self::Protocol,
            DockerError::Nameless { uid: _ } => Self::NoUser,
            DockerError::Denied { socket: _, source: GroupRefusal::Unlisted { user: _ } | GroupRefusal::Grouped } => Self::NoPerm,
            DockerError::Denied { socket: _, source: GroupRefusal::Group(_) } => Self::OsFile,
            DockerError::Held(_) => Self::CantCreat,
            DockerError::Cleanup { failure, .. } | DockerError::GuestRecovery { failure, .. } => Self::from(failure.as_ref()),
            DockerError::Unreached { socket: _, source } | DockerError::Unrun { command: _, source } | DockerError::Io(source) => source.kind().into(),
            DockerError::Ssh(source) => source.into(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn reported(error: &DockerError) -> impl fmt::Display {
    fmt::from_fn(move |formatter| {
        write!(formatter, "{error}")?;
        core::iter::successors(core::error::Error::source(error), |cause| cause.source()).try_for_each(|cause| write!(formatter, ": {cause}"))
    })
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn answered(url: &str, status: &StatusCode, body: &str, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(formatter, "`{url}` answered {status}")?;
    match body {
        "" => Ok(()),
        _ => write!(formatter, ": {body}"),
    }
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn exited(at: &At, command: &str, status: &i64, said: &str, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    if said.is_empty() { write!(formatter, "`{command}` {at} exited {status}") } else { write!(formatter, "`{command}` {at} exited {status}: {said}") }
}

fn holders(names: &NEVec<Held>, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    let lines = names.iter().format_with("\n", |Held { name, holder }, line| {
        let (kind, id) = match holder {
            Holder::Container(id) => ("container", id),
            Holder::Network(id) => ("network", id),
            Holder::Endpoint(id) => return line(&format_args!("the network `{name}` has an endpoint held by container `{id}` outside this change")),
            Holder::ForeignAttachment(container) => return line(&format_args!("`{container}` is attached to network `{name}`, which this project does not own")),
            Holder::Bridge(fields) => return line(&format_args!("the project bridge `{name}` has incompatible settings for {}", fields.iter().format(", "))),
            Holder::VolumeAttachment(id) => return line(&format_args!("volume `{name}` is attached to container `{id}`")),
            Holder::Volume => return line(&format_args!("the name `{name}` is held by a volume, which the engine did not make: remove it, and run again")),
        };
        let by = fmt::from_fn(|by| match id {
            Some(id) => write!(by, "the {kind} `{id}`"),
            None => write!(by, "a {kind} Docker gives no id"),
        });
        line(&format_args!("the name `{name}` is held by {by}, which the engine did not make: remove or rename it, and run again"))
    });
    write!(formatter, "{lines}")
}
