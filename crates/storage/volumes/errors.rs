use core::{fmt, net::IpAddr, time::Duration};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use rustls_pki_types::pem;
use uuid::Uuid;
use zirbana_machine::MachineError;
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
    #[display("{}", other_transport(*expected, holder.as_deref()))]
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

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum VolumeRefusal {
    #[display("its files are missing")]
    Missing,
    #[display("its removal is not finished")]
    Removing,
    #[display("another one is called `{name}`")]
    Taken { name: String },
    #[display("its lock file names no record")]
    Unreadable,
    #[display("its owner is not recorded")]
    Unrecorded,
    #[display("nobody created it")]
    Vacant,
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
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Obstacles { .. } => ErrorKind::Unsupported,
            Self::Authorities { .. } => ErrorKind::AlreadyExists,
            Self::Unreadable(_) => ErrorKind::InvalidInput,
            Self::Service(ServiceError::Machine(failure)) | Self::Machine(failure) => failure.kind(),
            Self::Service(_) => ErrorKind::Other,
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
    #[error("this machine does not export `{}`. Ask the one that serves it", directory.display())]
    NotExported { directory: PathBuf },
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
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Obstacles { .. } | Self::Unidentified { .. } | Self::Sessionless { .. } => ErrorKind::Unsupported,
            Self::Detached { .. } | Self::NotExported { .. } => ErrorKind::NotFound,
            Self::Linked { .. } => ErrorKind::InvalidInput,
            Self::Owned { .. } | Self::Open { .. } => ErrorKind::AlreadyExists,
            Self::Handshake(failure) => failure.kind(),
            Self::Service(ServiceError::Machine(failure)) | Self::Machine(failure) => failure.kind(),
            Self::Closed { .. } | Self::Service(_) => ErrorKind::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    pub files: u64,
    pub took: Duration,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum VolumeError {
    #[error("`{host}` cannot mount `{}`: {refusal}", path.display())]
    Mount { host: String, path: PathBuf, refusal: MountRefusal },
    #[error("`{host}` cannot use volume `{name}` of `{}`: {refusal}", mount.display())]
    Volume { host: String, mount: PathBuf, name: String, refusal: VolumeRefusal },
    #[error("programs on `{host}` still have `{}` mounted at {}", path.display(), mounts.iter().map(|mount| mount.display()).format(", "))]
    InUse { host: String, path: PathBuf, mounts: BTreeSet<PathBuf> },
    #[error("a transfer into volume `{name}` still runs, as `{host}` sees it")]
    Busy { host: String, name: String },
    #[error("another machine took the lock at `{}` and changed the record while `{host}` was cut off. This call changed nothing. Make it again", lock.display())]
    Superseded { host: String, lock: PathBuf },
    #[error("`{host}` could not write to `{}`: {reason}. It may have lost this lock in an outage and changed nothing. Make the call again, and look at the disk if that fails too", lock.display())]
    Unwritten { host: String, lock: PathBuf, reason: String },
    #[error("the programs of volume `{name}` would stand still for longer than {limit:?}{}", on_look(*look, host))]
    Slow { host: String, name: String, limit: Duration, look: Option<Look> },
    #[error("the files of `{}` on `{host}` changed while they were read", path.display())]
    Changed { host: String, path: PathBuf },
    #[error("`{}` on `{host}` is no file, folder or link, so no version can hold it", path.display())]
    SpecialFile { host: String, path: PathBuf },
    #[error("volume `{name}` on `{host}` has no version {id}")]
    UnknownVersion { host: String, name: String, id: VersionId },
    #[error("no archive is staged for restore {id}")]
    Unstaged { id: Uuid },
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Service(#[from] ServiceError),
}

impl VolumeError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Mount { refusal, .. } => refusal.kind(),
            Self::InUse { .. } | Self::Busy { .. } | Self::Changed { .. } => ErrorKind::ResourceBusy,
            Self::Superseded { .. } | Self::Unwritten { .. } => ErrorKind::Interrupted,
            Self::Slow { .. } => ErrorKind::TimedOut,
            Self::SpecialFile { .. } => ErrorKind::InvalidInput,
            Self::Volume { refusal: VolumeRefusal::Taken { .. }, .. } => ErrorKind::AlreadyExists,
            Self::Volume { .. } | Self::UnknownVersion { .. } | Self::Unstaged { .. } => ErrorKind::NotFound,
            Self::Handshake(failure) => failure.kind(),
            Self::Machine(failure) | Self::Service(ServiceError::Machine(failure)) => failure.kind(),
            Self::Service(_) => ErrorKind::Other,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn on_look(look: Option<Look>, host: &str) -> impl fmt::Display {
    fmt::from_fn(move |formatter| match look {
        Some(Look { files, took }) => write!(formatter, ". `{host}` needs {:.1} s for a look at its {files} files", took.as_secs_f64()),
        None => Ok(()),
    })
}

fn remarks(messages: &str) -> impl fmt::Display { fmt::from_fn(move |formatter| messages.lines().try_for_each(|message| write!(formatter, "\n  {message}"))) }

fn other_transport(expected: Option<Authentication>, holder: Option<&Path>) -> impl fmt::Display {
    fmt::from_fn(move |formatter| {
        match expected {
            Some(authentication) => write!(formatter, "it needs a connection with `{authentication}`"),
            None => write!(formatter, "it needs a connection without encryption"),
        }?;
        match holder {
            Some(holder) => write!(formatter, ", and got the one that `{}` has to the same server", holder.display()),
            None => write!(formatter, ", and got another one"),
        }
    })
}
