#![feature(default_field_values, deref_patterns, iter_next_chunk, once_cell_try)]
use core::fmt;
use core::net::AddrParseError;
use core::num::{NonZero, ParseIntError};
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::ExitStatus;

use bollard::errors::Error;
use http::StatusCode;
use http::header::HeaderName;
use itertools::Itertools;
use nonempty_collections::NEVec;
use shlex::QuoteError;
use sysexits::ExitCode;
use zirbana_document::Refusal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display, derive_more::Error)]
pub enum Unready {
    #[display("it exited before its probe passed")]
    Exited,
    #[display("Docker reports it is paused")]
    Paused,
    #[display("no readiness probe completed before the deadline")]
    Unprobed,
    #[display("`{command}` last exited {status}{}", fmt::from_fn(|formatter| said.iter().filter(|said| !said.is_empty()).try_for_each(|said| write!(formatter, ": {said}"))))]
    Failed { command: String, status: i64, said: Option<String> },
    #[display("one or more published ports did not answer before the deadline")]
    Unforwarded,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const STARTS: &str = cfg_select! {
    target_os = "macos" => "`zirbana up` starts the engine's Linux guest, which runs Docker",
    _ => "`sudo systemctl enable --now docker.socket` starts Docker",
};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum At {
    #[display("here")]
    Here,
    #[display("in a container of `{_0}`")]
    Container(String),
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Call {
    #[display("`{url}`")]
    Fetch { url: &'static str },
    #[display("port {port}")]
    Probe { port: NonZero<u16> },
    #[display("`{command}`")]
    Command { command: String },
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
    Bridge(Vec<&'static str>),
    Volume,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum GroupRefusal {
    #[error("group `{GROUP}` does not list user `{user}`: `sudo usermod -aG {GROUP} {user}` adds it")]
    Unlisted { user: String },
    #[error("this process already holds group `{GROUP}`, so running it again under `sg {GROUP}` reaches Docker no further")]
    Grouped,
    #[error("`/etc/group` names group `{GROUP}` by an id that is no number")]
    Group(#[from] ParseIntError),
    #[error("a word of the command run again under `sg {GROUP}` holds a NUL byte, which no word of a shell holds")]
    Nul(#[from] QuoteError),
}

#[derive(Debug, thiserror::Error)]
pub enum DockerError {
    #[error(transparent)]
    Docker(Error),
    #[error(
        "Docker answers an older API than this engine speaks, and `curl -fsSL {SCRIPT} -o install.sh && \
         echo '{}  install.sh' | sha256sum -c && sudo sh install.sh --version {RELEASE}` installs Docker {RELEASE}, \
         the release the engine pins",
        hex::encode(SCRIPT_SHA256)
    )]
    Outdated { source: Error },
    #[error("Docker holds loopback port {port} for another container, so it published none of this container's ports")]
    Allocated { port: NonZero<u16>, source: Error },
    #[error("Docker answered of `{subject}` with no value its API requires")]
    Unanswered { subject: String },
    #[error("`{name}` removes itself on stop, so Docker cannot retain it during a service cutover")]
    Unretainable { name: String },
    #[error("Docker's archive of `{path}` in `{container}` holds no file")]
    Unarchived { container: String, path: String },
    #[error("Docker's start time of `{container}` is no timestamp")]
    Started { container: String, source: jiff::Error },
    #[error("Docker published a port of `{container}` that is no number")]
    Ported { container: String, source: ParseIntError },
    #[error("user id {uid} of this process names no user of `/etc/passwd`")]
    Nameless { uid: u32 },
    #[error("could not reach `{}`", socket.display())]
    Unreached { socket: PathBuf, source: io::Error },
    #[error("no daemon answers `{}`: {STARTS}", socket.display())]
    Stopped { socket: PathBuf },
    #[error("`{}` refuses this process", socket.display())]
    Denied { socket: PathBuf, source: GroupRefusal },
    #[error("`{name}` is not ready by its `keep.ready`: {reason}")]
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
    #[error("{call} answered with no `{header}` this engine reads")]
    Headerless { call: Call, header: HeaderName },
    #[error("{call} got no whole answer")]
    Sent { call: Call, source: reqwest::Error },
    #[error("the HTTPS client could not start")]
    Client(#[source] reqwest::Error),
    #[error(fmt = answered)]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} broke off before its answer ended")]
    Exchange { call: Call, source: hyper::Error },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error("home `{}` is {bytes} bytes, past the {longest} bytes Lima's guest sockets under `~/.zirbana/lima` allow", home.display())]
    Home { home: PathBuf, bytes: usize, longest: usize },
    #[error("Lima listed the engine's guest in a form the engine cannot read")]
    Listed(#[from] serde_path_to_error::Error<serde_json::Error>),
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
    #[error("`{}` is no UTF-8, where a supervisor's file holds each path as text", path.display())]
    NonUtf8Path { path: PathBuf },
    #[error("`{}` names a folder Docker's search path cannot hold", path.display())]
    InvalidSearchPath { path: PathBuf, source: std::env::JoinPathsError },
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("the store keeps no loopback port for {}", ports.iter().format(", "))]
    Unported { ports: NEVec<zirbana_plan::InstancePort> },
}

impl DockerError {
    pub(crate) fn ended(command: String, status: ExitStatus, said: &[u8]) -> Self {
        match (status.code(), status.signal()) {
            (Some(code), _) => Self::Exited { at: At::Here, command, status: i64::from(code), said: String::from_utf8_lossy(said).into_owned() },
            (None, signal) => Self::Signalled { at: At::Here, command, signal: signal.map_or_else(|| status.to_string(), |number| number.to_string()) },
        }
    }
}

impl From<Error> for DockerError {
    fn from(value: Error) -> Self { classified(value, Self::Docker) }
}

impl From<DockerError> for NEVec<DockerError> {
    fn from(value: DockerError) -> Self { Self::new(value) }
}

impl From<&DockerError> for ExitCode {
    fn from(value: &DockerError) -> Self {
        match value {
            DockerError::Sent { call: _, source } if source.is_builder() => Self::Software,
            DockerError::Client(_) | DockerError::Hash(_) | DockerError::Denied { socket: _, source: GroupRefusal::Nul(_) } => Self::Software,
            DockerError::Exited { at: At::Container(_), command: _, status: _, said: _ }
            | DockerError::Unread { file: _, source: _ }
            | DockerError::Time(_)
            | DockerError::Instant(_)
            | DockerError::NonUtf8Path { path: _ }
            | DockerError::Refused(_)
            | DockerError::Unported { ports: _ } => Self::DataErr,
            DockerError::Docker(_)
            | DockerError::Outdated { source: _ }
            | DockerError::Stopped { socket: _ }
            | DockerError::Unready { name: _, reason: _ }
            | DockerError::Exited { at: At::Here, command: _, status: _, said: _ }
            | DockerError::Signalled { at: _, command: _, signal: _ }
            | DockerError::Sent { call: _, source: _ }
            | DockerError::Exchange { call: _, source: _ }
            | DockerError::Answered { call: _, status: _, body: _ }
            | DockerError::Mismatch { url: _, pinned: _, found: _ }
            | DockerError::Unpacked { url: _, member: _ } => Self::Unavailable,
            DockerError::Allocated { port: _, source: _ } => Self::TempFail,
            DockerError::Unanswered { subject: _ }
            | DockerError::Unarchived { container: _, path: _ }
            | DockerError::Started { container: _, source: _ }
            | DockerError::Ported { container: _, source: _ }
            | DockerError::Headerless { call: _, header: _ }
            | DockerError::Listed(_)
            | DockerError::Platformless
            | DockerError::Addressed { container: _, address: _, source: _ }
            | DockerError::Counted { container: _, said: _, source: _ }
            | DockerError::Gateway(_) => Self::Protocol,
            DockerError::Home { home: _, bytes: _, longest: _ } | DockerError::InvalidSearchPath { path: _, source: _ } | DockerError::Unretainable { name: _ } => Self::Config,
            DockerError::Nameless { uid: _ } => Self::NoUser,
            DockerError::Denied { socket: _, source: GroupRefusal::Unlisted { user: _ } | GroupRefusal::Grouped } => Self::NoPerm,
            DockerError::Denied { socket: _, source: GroupRefusal::Group(_) } => Self::OsFile,
            DockerError::Held(_) => Self::CantCreat,
            DockerError::Unreached { socket: _, source } | DockerError::Unrun { command: _, source } | DockerError::Io(source) => source.kind().into(),
            DockerError::Ssh(source) => source.into(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn classified(source: Error, unclassified: impl FnOnce(Error) -> DockerError) -> DockerError {
    match source {
        Error::DockerResponseServerError { status_code, message } if outdated(status_code, &message) => DockerError::Outdated { source: Error::DockerResponseServerError { status_code, message } },
        Error::DockerResponseServerError { status_code, message } if let Some(port) = allocated(status_code, &message) =>
            DockerError::Allocated { port, source: Error::DockerResponseServerError { status_code, message } },
        Error::IOError { err } => match err.downcast::<DockerError>().map_err(io::Error::downcast::<zirbana_ssh::SshError>) {
            Ok(carried) => carried,
            Err(Ok(carried)) => DockerError::Ssh(carried),
            Err(Err(other)) => unclassified(Error::IOError { err: other }),
        },
        unread => unclassified(unread),
    }
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn answered(call: &Call, status: &StatusCode, body: &str, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    if body.is_empty() { write!(formatter, "{call} answered {status}") } else { write!(formatter, "{call} answered {status}: {body}") }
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

// --- [COMPOSITION] ---------------------------------------------------------------------

mod access;
mod command;
mod container;
mod convergence;
mod deadline;
mod download;
mod endpoint;
mod file;
mod group;
mod guest;
mod networking;
mod probe;
mod project;
mod replacement;
mod resources;
mod sweep;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use access::{Account, GROUP, Provision, RELEASE, SCRIPT, SCRIPT_SHA256, accessed, installing, login, provisioned, regrouped};
pub use container::{Formed, Gate, ImageSelector, PartLifetime, Wanted, created, fronts, helper, parts, published, wanted};
pub use convergence::{Change, Dependencies, ProjectObservation, Resource, Steps, changed, create, discarded, gone, inspect_container, observe_project, planned, same_revision, upload, warned};
pub use deadline::{Record, due, held, renewal, renewed, timed};
pub use download::{Packed, client, exchanged, fetched, installed, staged};
pub use endpoint::{Daemon, Docker, Gateway, HOST_NAME, Reach, Store, allocated, configured, daemon, dialed, endpoint, gateway, local, observe_daemon, opened, outdated, reached, stopped};
pub use file::{archived, read, written};
pub use group::{ReplacementGroup, recover_groups};
pub use guest::{Guest, LISTED, agent, carried, file, guest, observe_guest, prepared, running, steps};
pub use networking::clear_network;
pub use probe::{DIGEST, PIN, ready, ready_at, tried};
pub use project::{HELPER, Label, Project, SessionHome, belongs, config_hash, containers, labelled, labels, name, network, project, session_labels, unit};
pub use replacement::replacement_body;
pub use sweep::{SessionObjects, Sweep, SweepObservation, cleared, expiring_labels, observe_expiry, removed, renewing, swept, unlink_socket};
