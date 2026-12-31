use core::{fmt, net::IpAddr, time::Duration};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::PathBuf;

use itertools::Itertools;
use rustls_pki_types::pem;
use uuid::Uuid;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::ServiceError;

use crate::Authentication;
use crate::handshake::Role;
use crate::manifest::VersionId;
use crate::mounts::Format;
use crate::obstacles::Obstacle;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REFUSALS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum MountRefusal {
    #[display("the device must be a writable whole disk with no other root mounts")]
    Unavailable,
    #[display("the disk needs an existing {_0} filesystem")]
    Unformatted(Format),
    #[display("the disk has signatures of {_0}")]
    Signed(String),
    #[display("filesystem {_0} is missing, has another type or is on another device")]
    Changed(Uuid),
    #[display("`{}` already has the filesystem UUID", _0.display())]
    Duplicate(PathBuf),
    #[display("another filesystem or file is there")]
    Occupied,
    #[display("`{}` holds other settings", _0.display())]
    ForeignUnit(PathBuf),
    #[display("its source is not mounted there with read and write access")]
    Unmounted,
    #[display("the server asks for a certificate of this machine")]
    Unidentified,
    #[display(
        "it needs a connection {}, and got {}",
        expected.map_or_else(|| "without encryption".to_owned(), |authentication| format!("with `{authentication}`")),
        holder.as_ref().map_or_else(|| "another one".to_owned(), |holder| format!("the one that `{}` has to the same server", holder.display()))
    )]
    OtherTransport { expected: Option<Authentication>, holder: Option<PathBuf> },
    #[display("its server does not answer")]
    Unresponsive,
    #[display("this machine exports it, and its clients do not see locks taken here. Mount the export on this machine as well")]
    Exported,
}

impl MountRefusal {
    const fn kind(&self) -> ErrorKind {
        match self {
            Self::Unavailable | Self::Occupied | Self::OtherTransport { .. } | Self::Unresponsive => ErrorKind::ResourceBusy,
            Self::Unformatted(_) | Self::Unidentified | Self::Exported => ErrorKind::InvalidInput,
            Self::Signed(_) | Self::Duplicate(_) | Self::ForeignUnit(_) => ErrorKind::AlreadyExists,
            Self::Changed(_) | Self::Unmounted => ErrorKind::NotFound,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display("a look at its {files} files takes {:.1} s", took.as_secs_f64())]
pub struct Look {
    pub files: u64,
    pub took: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[non_exhaustive]
pub enum VolumeRefusal {
    #[display("nobody created it")]
    Vacant,
    #[display("another owner has it")]
    Taken,
    #[display("its files are missing")]
    Missing,
    #[display("its lock file names no record")]
    Unreadable,
    #[display("it holds files that programs write. Versions need a volume of their own")]
    Data,
    #[display("it holds versions, which no program writes to. Other files need a volume of their own")]
    Dataset,
    #[display("programs still have it mounted at {}", _0.iter().map(|mount| mount.display()).format(", "))]
    InUse(BTreeSet<PathBuf>),
    #[display("a transfer into it still runs")]
    Busy,
    #[display("another machine took its lock and changed the record while this one was cut off. This call changed nothing. Make it again")]
    Superseded,
    #[display("its lock cannot be written: {_0}. The machine may have lost it in an outage and changed nothing. Make the call again, and look at the disk if that fails too")]
    Unwritten(String),
    #[display("its programs would stand still for longer than {limit:?}{}", look.iter().format_with("", |look, out| out(&format_args!(", as {look}"))))]
    Slow { limit: Duration, look: Option<Look> },
    #[display("its files changed while they were read")]
    Changed,
    #[display("it is no file, folder or link, so no version can hold it")]
    Special,
    #[display("it has no version {_0}")]
    UnknownVersion(VersionId),
    #[display("the archive holds version {found}, and not {expected}")]
    OtherVersion { expected: VersionId, found: VersionId },
    #[display("no archive is staged for restore {_0}")]
    Unstaged(Uuid),
}

impl VolumeRefusal {
    pub(crate) fn at(self, machine: &Machine, path: PathBuf) -> VolumeError { VolumeError::Volume { host: machine.host().into_owned(), path, refusal: self } }

    const fn kind(&self) -> ErrorKind {
        match self {
            Self::InUse(_) | Self::Busy | Self::Changed => ErrorKind::ResourceBusy,
            Self::Superseded | Self::Unwritten(_) => ErrorKind::Interrupted,
            Self::Slow { .. } => ErrorKind::TimedOut,
            Self::Data | Self::Dataset | Self::Special | Self::OtherVersion { .. } => ErrorKind::InvalidInput,
            Self::Taken => ErrorKind::AlreadyExists,
            Self::Vacant | Self::Missing | Self::Unreadable | Self::UnknownVersion(_) | Self::Unstaged(_) => ErrorKind::NotFound,
        }
    }
}

// --- [FAILURES]

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum HandshakeError {
    #[error("`{host}` cannot encrypt NFS: {}", obstacles.iter().format(", "))]
    Obstacles { host: String, obstacles: Vec<Obstacle> },
    #[error("`{host}` has one certificate as {role} of NFS, and no certificate of {} is trusted by all of them. Give each the authorities of the others", owners.iter().format(", "))]
    Authorities { host: String, role: Role, owners: BTreeSet<Uuid> },
    #[error("the authorities for NFS cannot be read")]
    Unreadable(#[from] pem::Error),
    #[error(transparent)]
    Service(#[from] ServiceError),
    #[error(transparent)]
    Machine(#[from] MachineError),
}

impl HandshakeError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Obstacles { .. } => ErrorKind::Unsupported,
            Self::Authorities { .. } => ErrorKind::AlreadyExists,
            Self::Unreadable(_) => ErrorKind::InvalidInput,
            Self::Service(failure) => failure.kind(),
            Self::Machine(failure) => failure.kind(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServerError {
    #[error("`{host}` cannot serve NFS: {}", obstacles.iter().format(", "))]
    Obstacles { host: String, obstacles: Vec<Obstacle> },
    #[error("`{}` is not mounted, and the NFS server keeps records of its clients there. Mount it, or end the exports of {} from it", mount.display(), owners.iter().format(", "))]
    Detached { mount: PathBuf, owners: BTreeSet<Uuid> },
    #[error("`{}` leads to `{}` through a link, which NFS clients cannot follow. Export that path", directory.display(), target.display())]
    Linked { directory: PathBuf, target: PathBuf },
    #[error("the filesystem of `{}` has no UUID, by which another machine could serve the files its clients have open. Export from one that has it, such as XFS or ext4", directory.display())]
    Unidentified { directory: PathBuf },
    #[error("{owner} already exports `{}`. End its export first, or choose a directory beside it", directory.display())]
    Owned { directory: PathBuf, owner: Uuid },
    #[error("this machine exports nothing of {owner}. Ask the one that serves it")]
    NotExported { owner: Uuid },
    #[error("the NFS server does not export `{}` to {client}{}", directory.display(), remarks(messages))]
    Closed { directory: PathBuf, client: IpAddr, messages: String },
    #[error("`{}` is still open to `{client}`, as `{}` is exported to it. Take that line out of `/etc/exports` and `/etc/exports.d`{}", directory.display(), export.display(), remarks(messages))]
    Open { directory: PathBuf, export: PathBuf, client: String, messages: String },
    #[error("the NFS server answers the versions `{versions}`, and nobody can wait for a request without a session. Turn NFS 3 and 4.0 off")]
    Sessionless { versions: String },
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    #[error(transparent)]
    Service(#[from] ServiceError),
    #[error(transparent)]
    Machine(#[from] MachineError),
}

impl ServerError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Obstacles { .. } | Self::Unidentified { .. } | Self::Sessionless { .. } => ErrorKind::Unsupported,
            Self::Detached { .. } | Self::NotExported { .. } => ErrorKind::NotFound,
            Self::Linked { .. } => ErrorKind::InvalidInput,
            Self::Owned { .. } | Self::Open { .. } => ErrorKind::AlreadyExists,
            Self::Handshake(failure) => failure.kind(),
            Self::Service(failure) => failure.kind(),
            Self::Machine(failure) => failure.kind(),
            Self::Closed { .. } => ErrorKind::Other,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum VolumeError {
    #[error("`{host}` cannot mount `{}`: {refusal}", path.display())]
    Mount { host: String, path: PathBuf, refusal: MountRefusal },
    #[error("`{host}` cannot use `{}`: {refusal}", path.display())]
    Volume { host: String, path: PathBuf, refusal: VolumeRefusal },
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Service(#[from] ServiceError),
}

impl VolumeError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Mount { refusal, .. } => refusal.kind(),
            Self::Volume { refusal, .. } => refusal.kind(),
            Self::Handshake(failure) => failure.kind(),
            Self::Machine(failure) => failure.kind(),
            Self::Service(failure) => failure.kind(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn remarks(messages: &str) -> impl fmt::Display { fmt::from_fn(move |formatter| messages.lines().try_for_each(|message| write!(formatter, "\n  {message}"))) }
