use core::fmt;
use core::num::{NonZero, ParseIntError};
use core::time::Duration;
use std::env::JoinPathsError;
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::string::FromUtf8Error;

use bollard::errors::Error;
use gix::ObjectId;
use gix::bstr::BString;
use http::StatusCode;
use http::header::{HeaderName, InvalidHeaderValue};
use itertools::Itertools as _;
use jiff::fmt::friendly::SpanPrinter;
use nonempty_collections::NEVec;
use oci_spec::image::Digest;
use russh::keys::ssh_key::Fingerprint;
use url::ParseError;
use zirbana_catalog::Member;
use zirbana_planner::PlanError;
use zirbana_planner::docker::access::{RELEASE, SCRIPT, SCRIPT_SHA256};
use zirbana_planner::docker::{allocated, outdated};
use zirbana_store::Exchange;
use zirbana_types::{Generated, Name};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unready {
    #[display("it exited before its probe passed")]
    Exited,
    #[display("Docker reported it no `healthy` within its `within`")]
    Unhealthy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unended {
    #[display("ended with no exit status")]
    Statusless,
    #[display("was refused by the SSH server")]
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unforwarded {
    #[display("its SSH server needs `AllowTcpForwarding yes`")]
    Disallowed,
    #[display("another process of the machine holds it")]
    Held,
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
    #[display("on `{_0}`")]
    Host(String),
    #[display("in a container of `{_0}`")]
    Container(String),
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Call {
    #[display("`{url}`")]
    Fetch { url: &'static str },
    #[display("Doppler's read of the config `{config}` of its project `{project}`")]
    Doppler { project: Name, config: Name },
    #[display("SeaweedFS's `{action}` of `{share}`")]
    Seaweedfs { action: &'static str, share: String },
    #[display("the tunnelled registry's `GET {path}`")]
    Registry { path: String },
    #[display("the registry's read of `{reference}`")]
    Manifest { reference: String },
    #[display("port {port}")]
    Probe { port: NonZero<u16> },
    #[display("BuildKit's build of `{name}`")]
    Solve { name: String },
    #[display("PostgreSQL's session of `{role}` on database `{database}`")]
    Postgres { role: String, database: String },
    #[display("Valkey's `{command}` of user `{user}`")]
    Valkey { user: String, command: &'static str },
    #[display("the evaluation in a container of `{image}`")]
    Evaluation { image: String },
    #[display("`{command}`")]
    Command { command: String },
    #[display("the SSH connection to `{host}`")]
    Ssh { host: String },
    #[display("the stop of launchd job `{job}`")]
    Stop { job: String },
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Unbuilt {
    #[error("is under large-file storage, which a builder checks out as its pointer file")]
    Stored,
    #[error("is a submodule holding uncommitted work, which its commit leaves out")]
    Unclean,
    #[error("is a submodule of a remote no builder reaches, which fetches over `http`, `https`, or `git` with no credential")]
    Unreached,
    #[error("is a submodule whose relative URL resolves to no URL against its superproject's remote: {0}")]
    Unresolved(ParseError),
    #[error("is a submodule whose URL holds a NUL character, which no command line carries")]
    Nul,
    #[error("is unmerged outside the paths, and Git writes no tree of an index holding it")]
    Unmerged,
    #[error("is conflicted in Jujutsu's working-copy commit, which holds each side under a `.jjconflict-*` folder a builder checks out as files")]
    Conflicted,
}

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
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
    #[error("Docker could not read `{image}` from its registry")]
    Registry { image: String, source: Error },
    #[error("Docker answered of `{subject}` with no value its API requires")]
    Unanswered { subject: String },
    #[error("`{image}` is no longer at {digest}, the digest `plan` read for it")]
    Moved { image: String, digest: Digest },
    #[error("the build reached {built}, where the catalog's pin names {pinned}")]
    Unreproduced { built: Digest, pinned: Digest },
    #[error("{call} answered the digest `{found}`, which this engine cannot read")]
    Misdigested { call: Call, found: String, source: oci_spec::OciSpecError },
    #[error("BuildKit failed the build of `{name}`")]
    Unsolved { name: String, source: Box<tonic::Status> },
    #[error("Docker published a port of `{container}` that is no number")]
    Ported { container: String, source: ParseIntError },
    #[error("user id {uid} of this process names no user of `/etc/passwd`")]
    Nameless { uid: u32 },
    #[error("could not reach `{}`", socket.display())]
    Unreached { socket: PathBuf, source: io::Error },
    #[error("no daemon answers `{}`: {STARTS}", socket.display())]
    Stopped { socket: PathBuf },
    #[error("`{}` refuses this process", socket.display())]
    Denied { socket: PathBuf, source: Box<PlanError> },
    #[error("`{name}` is not ready by its `keep.ready`: {reason}")]
    Unready { name: String, reason: Unready },
    #[error("daemon `{name}` passed no probe within {}", SpanPrinter::new().unsigned_duration_to_string(.within))]
    Missed { name: String, within: Duration, source: Box<Self> },
    #[error("`{command}` could not run")]
    Unrun { command: String, source: io::Error },
    #[error(fmt = exited)]
    Exited { at: At, command: String, status: i64, said: String },
    #[error("`{host}` presented the host key {presented}, where the store keeps {kept}")]
    HostKey { host: String, kept: Box<Fingerprint>, presented: Box<Fingerprint> },
    #[error("`{host}` refused `{user}` by the key the secret store holds for it")]
    Login { host: String, user: String },
    #[error("`{host}` refused a remote forward of its loopback port {port}: {reason}")]
    Forward { host: String, port: u32, reason: Unforwarded },
    #[error("`{command}` {at} ended by the signal {signal}")]
    Signalled { at: At, command: String, signal: String },
    #[error("`{command}` {at} printed no SHA-256 digest")]
    Undigested { at: At, command: String, source: hex::FromHexError },
    #[error("`{command}` on `{host}` {reason}")]
    Unended { host: String, command: String, reason: Unended },
    #[error("an SSH connection failed")]
    Ssh(#[source] Box<russh::Error>),
    #[error("{call} accepts no connection")]
    Connect { call: Call, source: io::Error },
    #[error("{call} accepts no channel of the machine's SSH connection")]
    Channel { call: Call, source: Box<russh::Error> },
    #[error("{call} is a request HTTP cannot state")]
    Request { call: Call, source: http::Error },
    #[error("{call} got no whole answer")]
    Sent { call: Call, source: Exchange },
    #[error("{call} broke off before its answer ended")]
    Exchange { call: Call, source: hyper::Error },
    #[error(fmt = answered)]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} gave no answer within {}", SpanPrinter::new().unsigned_duration_to_string(.within))]
    Stalled { call: Call, within: Duration },
    #[error("{call} answered JSON this engine cannot read")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{call} answered with no `{header}` this engine reads")]
    Headerless { call: Call, header: HeaderName },
    #[error("{call} answered XML this engine cannot read")]
    Unparsed { call: Call, source: Box<quick_xml::DeError> },
    #[error("`{url}` redirected to no URL")]
    Redirected { url: &'static str, source: ParseError },
    #[error("`{url}` answered bytes of SHA-256 {}, where the engine pins {}", hex::encode(.found), hex::encode(.pinned))]
    Mismatch { url: &'static str, pinned: [u8; 32], found: [u8; 32] },
    #[error("`{url}` holds no `{member}`")]
    Unpacked { url: &'static str, member: &'static str },
    #[error("{call} cannot send `DOPPLER_TOKEN`, which holds a byte no HTTP header carries")]
    Token { call: Call, source: InvalidHeaderValue },
    #[error("`PGOPTIONS` is set, whose settings every connection of a share procedure would send")]
    Options,
    #[error("the store's record of `{instance}` holds no {word}")]
    Unkept { instance: Name, word: Generated },
    #[error("the store's record of `{instance}` holds no {word} of `{share}`")]
    Keyless { instance: Name, share: String, word: Generated },
    #[error("{member} serves no share")]
    Unshared { member: Member },
    #[error("database `{database}` holds version {installed} of the work schema, where this engine installs versions {} to {}", zirbana_worker::MINIMUM, zirbana_worker::version())]
    Version { database: String, installed: i64 },
    #[error("the work schema did not install in database `{database}`")]
    Work { database: String, source: zirbana_worker::WorkerError },
    #[error("{call} failed")]
    Postgres { call: Call, source: Box<sqlx::Error> },
    #[error("{call} failed")]
    Valkey { call: Call, source: redis::RedisError },
    #[error("`{share}` names no bucket")]
    Bucket { share: String, source: rusty_s3::BucketError },
    #[error(fmt = unsnapped)]
    Unsnapped { refused: NEVec<(BString, Unbuilt)> },
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error("commit {commit} holds a time no timestamp holds")]
    Dated { commit: ObjectId, source: jiff::Error },
    #[error("`{}` holds no record this engine reads", file.display())]
    Unread { file: PathBuf, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{}` holds a modification time no timestamp holds", file.display())]
    Modified { file: PathBuf, source: jiff::Error },
    #[error("`{}` holds no UTF-8 text", file.display())]
    Text { file: PathBuf, source: FromUtf8Error },
    #[error("could not walk the folder `{}`", folder.display())]
    Folder { folder: PathBuf, source: ignore::Error },
    #[error("the engine's folder holds `:`, which `PATH` cannot")]
    Path(#[from] JoinPathsError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Plan(Box<PlanError>),
}

impl DriverError {
    pub(crate) fn registry(image: String, source: Error) -> Self { classified(source, |unread| Self::Registry { image, source: unread }) }

    pub(crate) fn ended(command: String, status: ExitStatus, said: &[u8]) -> Self {
        match (status.code(), status.signal()) {
            (Some(code), _) => Self::Exited { at: At::Here, command, status: i64::from(code), said: String::from_utf8_lossy(said).into_owned() },
            (None, signal) => Self::Signalled { at: At::Here, command, signal: signal.map_or_else(|| status.to_string(), |number| number.to_string()) },
        }
    }
}

impl From<Error> for DriverError {
    fn from(value: Error) -> Self { classified(value, Self::Docker) }
}

impl From<PlanError> for DriverError {
    fn from(value: PlanError) -> Self { Self::Plan(Box::new(value)) }
}

impl From<russh::Error> for DriverError {
    fn from(value: russh::Error) -> Self { Self::Ssh(Box::new(value)) }
}

impl From<DriverError> for NEVec<DriverError> {
    fn from(value: DriverError) -> Self { Self::new(value) }
}

fn classified(source: Error, unclassified: impl FnOnce(Error) -> DriverError) -> DriverError {
    match source {
        Error::DockerResponseServerError { status_code, message } if outdated(status_code, &message) => {
            let refused = Error::DockerResponseServerError { status_code, message };
            DriverError::Outdated { source: refused }
        }
        Error::DockerResponseServerError { status_code, message } if let Some(port) = allocated(status_code, &message) => {
            let refused = Error::DockerResponseServerError { status_code, message };
            DriverError::Allocated { port, source: refused }
        }
        Error::IOError { err } => match err.downcast::<DriverError>() {
            Ok(carried) => carried,
            Err(other) => unclassified(Error::IOError { err: other }),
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

fn unsnapped(refused: &NEVec<(BString, Unbuilt)>, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(formatter, "{}", refused.iter().format_with("; ", |(path, reason), write| write(&format_args!("`{path}` {reason}"))))
}
