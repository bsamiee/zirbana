use zirbana_service_manager::supervision::Scope;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Directory {
    Engine,
    Daemons,
    Logs,
    Deadlines,
    Session,
    Fixture,
    Store,
    Readings,
    Checkouts,
    Lima,
}

// --- [VALUES] --------------------------------------------------------------------------

macro_rules! product {
    () => {
        "zirbana"
    };
}

pub const SESSION_NAME: &str = "session";

pub const LIMA_INSTANCE: &str = product!();

pub const RESOURCE_PREFIX: &str = concat!(product!(), ".");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineHome<'home> {
    User(&'home Path),
    System,
}

impl<'home> EngineHome<'home> {
    #[must_use]
    pub const fn new(scope: Scope, home: &'home Path) -> Self {
        match scope {
            Scope::User => Self::User(home),
            Scope::System => Self::System,
        }
    }

    #[must_use]
    pub const fn scope(self) -> Scope {
        match self {
            Self::User(_) => Scope::User,
            Self::System => Scope::System,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Location<'name> {
    Data,
    MaintenanceLock,
    InstallLock,
    Directory(Directory),
    Engine { version: &'name str },
    Log { name: &'name str },
    Deadline { id: &'name str },
    Socket { version: &'name str },
    SocketLock { version: &'name str },
    SessionLock { version: &'name str },
    FixtureLock { instance: &'name str },
    Checkout { project: &'name str },
    CheckoutLock { project: &'name str },
    Guest,
    GuestLock,
    LimaRelease,
    Limactl,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl EngineHome<'_> {
    #[must_use]
    pub fn path(self, location: Location<'_>) -> PathBuf {
        let data = || match self {
            Self::User(home) => home.join(concat!(".", product!())),
            Self::System => PathBuf::from(concat!("/var/lib/", product!())),
        };
        let programs = || match self {
            Self::User(_) => data(),
            Self::System => PathBuf::from(concat!("/usr/local/sbin/", product!())),
        };
        let joined = |directory: Directory| data().join(directory.to_string());
        let run = |directory: Directory| programs().join(directory.to_string());
        let socket = |version, suffix| joined(Directory::Session).join(format!("{version}.{suffix}"));
        match location {
            Location::Data => data(),
            Location::MaintenanceLock => data().join("prune.lock"),
            Location::InstallLock => data().join("install.lock"),
            Location::Directory(Directory::Engine) => run(Directory::Engine),
            Location::Directory(directory) => joined(directory),
            Location::Engine { version } => run(Directory::Engine).join(version).join(product!()),
            Location::Log { name } => joined(Directory::Logs).join(format!("{name}.log")),
            Location::Deadline { id } => joined(Directory::Deadlines).join(id),
            Location::Socket { version } => socket(version, "sock"),
            Location::SocketLock { version } => socket(version, "sock.lock"),
            Location::SessionLock { version } => socket(version, "lock"),
            Location::FixtureLock { instance } => joined(Directory::Fixture).join(format!("{instance}.lock")),
            Location::Checkout { project } => joined(Directory::Checkouts).join(project),
            Location::CheckoutLock { project } => joined(Directory::Checkouts).with_added_extension("locks").join(project),
            Location::Guest => joined(Directory::Lima).join(LIMA_INSTANCE),
            Location::GuestLock => joined(Directory::Lima).join("start.lock"),
            Location::LimaRelease => data().join("tools/lima"),
            Location::Limactl => self.path(Location::LimaRelease).join(zirbana_lima::Lima::PROGRAM),
        }
    }
}

#[must_use]
pub fn path_digest(path: &Path) -> String { hex::encode(&Sha256::digest(path.as_os_str().as_encoded_bytes()).0[..6]) }
