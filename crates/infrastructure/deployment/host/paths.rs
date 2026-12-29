use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use zirbana_service_manager::supervision::Scope;

// --- [VALUES] --------------------------------------------------------------------------

macro_rules! product {
    () => {
        "zirbana"
    };
}

pub const SESSION_NAME: &str = "session";

pub const LIMA_INSTANCE: &str = product!();

pub const RESOURCE_PREFIX: &str = concat!(product!(), ".");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Directory {
    Engine,
    Controllers,
    Daemons,
    Logs,
    Deadlines,
    Session,
    Fixture,
    Store,
    Readings,
    Checkouts,
    Lima,
    Volumes,
    Workloads,
}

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
    Checkout { project: &'name str },
    CheckoutLock { project: &'name str },
    Checkouts,
    Controllers,
    CurrentEngine,
    CurrentVersion,
    Daemons,
    Data,
    Deadline { id: &'name str },
    Deadlines,
    Directory(Directory),
    DockerLock,
    DockerReceipt,
    Engine { version: &'name str },
    Engines,
    FixtureLock { instance: &'name str },
    Fixtures,
    Guest,
    InstallLock,
    Lima,
    LimaRelease,
    Limactl,
    Log { name: &'name str },
    Logs,
    MaintenanceLock,
    Programs,
    Readings,
    Revisions { project: &'name str },
    Sessions,
    Settings { project: &'name str },
    Store,
    Volumes,
    Workloads,
}

impl From<Directory> for Location<'_> {
    fn from(directory: Directory) -> Self {
        match directory {
            Directory::Engine => Self::Engines,
            Directory::Controllers => Self::Controllers,
            Directory::Daemons => Self::Daemons,
            Directory::Logs => Self::Logs,
            Directory::Deadlines => Self::Deadlines,
            Directory::Session => Self::Sessions,
            Directory::Fixture => Self::Fixtures,
            Directory::Store => Self::Store,
            Directory::Readings => Self::Readings,
            Directory::Checkouts => Self::Checkouts,
            Directory::Lima => Self::Lima,
            Directory::Volumes => Self::Volumes,
            Directory::Workloads => Self::Workloads,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl EngineHome<'_> {
    #[must_use]
    pub fn path(self, location: Location<'_>) -> PathBuf {
        let data = |name: &str| self.path(Location::Data).join(name);
        let program = |name: &str| match self {
            Self::User(_) => data(name),
            Self::System => Path::new(concat!("/usr/local/sbin/", product!())).join(name),
        };
        let lock = |name: &str| match self {
            Self::User(home) => PathBuf::from(format!("/tmp/{RESOURCE_PREFIX}{}.{name}.lock", path_digest(home))),
            Self::System => PathBuf::from(format!("/var/run/lock/{RESOURCE_PREFIX}{name}.lock")),
        };
        match location {
            Location::Checkout { project } => self.path(Location::Checkouts).join(project),
            Location::CheckoutLock { project } => data("checkouts.locks").join(project),
            Location::Checkouts => data("checkouts"),
            Location::Controllers => data("controllers"),
            Location::CurrentEngine => self.path(Location::CurrentVersion).join(product!()),
            Location::CurrentVersion => self.path(Location::Engines).join("current"),
            Location::Daemons => data("daemons"),
            Location::Data => match self {
                Self::User(home) => home.join(concat!(".", product!())),
                Self::System => PathBuf::from(concat!("/var/lib/", product!())),
            },
            Location::Deadline { id } => self.path(Location::Deadlines).join(id),
            Location::Deadlines => data("deadlines"),
            Location::Directory(directory) => self.path(directory.into()),
            Location::DockerLock => data("docker.lock"),
            Location::DockerReceipt => data("docker"),
            Location::Engine { version } => self.path(Location::Engines).join(version).join(product!()),
            Location::Engines => program("engine"),
            Location::FixtureLock { instance } => self.path(Location::Fixtures).join(format!("{instance}.lock")),
            Location::Fixtures => data("fixture"),
            Location::Guest => self.path(Location::Lima).join(LIMA_INSTANCE),
            Location::InstallLock => lock("install"),
            Location::Lima => data("lima"),
            Location::LimaRelease => data("tools/lima"),
            Location::Limactl => self.path(Location::LimaRelease).join(zirbana_lima::Lima::PROGRAM),
            Location::Log { name } => self.path(Location::Logs).join(format!("{name}.log")),
            Location::Logs => data("logs"),
            Location::MaintenanceLock => lock("prune"),
            Location::Programs => program("daemons"),
            Location::Readings => data("readings"),
            Location::Revisions { project } => self.path(Location::Checkout { project }).join(".revisions"),
            Location::Sessions => data("session"),
            Location::Settings { project } => self.path(Location::Checkout { project }).join(".settings"),
            Location::Store => data("store"),
            Location::Volumes => data("volumes"),
            Location::Workloads => data("workloads"),
        }
    }
}

#[must_use]
pub fn path_digest(path: &Path) -> String { hex::encode(&Sha256::digest(path.as_os_str().as_encoded_bytes()).0[..6]) }
