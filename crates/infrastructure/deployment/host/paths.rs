use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use zirbana_service_manager::supervision::Scope;

// --- [VALUES] --------------------------------------------------------------------------

macro_rules! product {
    () => {
        "zirbana"
    };
}

pub const LIMA_INSTANCE: &str = product!();
pub const RESOURCE_PREFIX: &str = concat!(product!(), ".");
pub(crate) const SESSION_NAME: &str = "session";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineHome<'home> {
    User(&'home Path),
    System,
}

impl<'home> EngineHome<'home> {
    pub const fn new(scope: Scope, home: &'home Path) -> Self {
        match scope {
            Scope::User => Self::User(home),
            Scope::System => Self::System,
        }
    }

    pub const fn scope(self) -> Scope {
        match self {
            Self::User(_) => Scope::User,
            Self::System => Scope::System,
        }
    }

    fn data(self, name: &str) -> PathBuf { self.path(Location::Data).join(name) }

    fn program(self, name: &str) -> PathBuf {
        match self {
            Self::User(_) => self.data(name),
            Self::System => Path::new(concat!("/usr/local/sbin/", product!())).join(name),
        }
    }

    fn lock(self, name: &str) -> PathBuf {
        match self {
            Self::User(home) => PathBuf::from(format!("/tmp/{RESOURCE_PREFIX}{}.{name}.lock", path_digest(home))),
            Self::System => PathBuf::from(format!("/var/run/lock/{RESOURCE_PREFIX}{name}.lock")),
        }
    }
}

macro_rules! locations {
    ($self:ident: $($location:ident $({ $name:ident })? => $path:expr,)+) => {
        #[derive(Debug, Clone, Copy)]
        pub enum Location<'name> { $($location $({ $name: &'name str })?),+ }

        impl EngineHome<'_> {
            pub fn path($self, location: Location<'_>) -> PathBuf {
                match location { $(Location::$location $({ $name })? => $path),+ }
            }
        }
    };
}

locations! {
    self:
    Checkout { project } => self.path(Location::Checkouts).join(project),
    CheckoutLock { project } => self.data("checkouts.locks").join(project),
    Checkouts => self.data("checkouts"),
    Controllers => self.data("controllers"),
    CurrentEngine => self.path(Location::CurrentVersion).join(product!()),
    CurrentVersion => self.path(Location::Engines).join("current"),
    Daemons => self.data("daemons"),
    Data => match self {
        Self::User(home) => home.join(concat!(".", product!())),
        Self::System => PathBuf::from(concat!("/var/lib/", product!())),
    },
    Deadlines => self.data("deadlines"),
    Descriptions => self.data("descriptions"),
    Disks => self.data("disks"),
    DockerLock => self.data("docker.lock"),
    DockerReceipt => self.data("docker"),
    Engine { version } => self.path(Location::Engines).join(version).join(product!()),
    Engines => self.program("engine"),
    Filesystems => self.data("filesystems"),
    Guest => self.path(Location::Lima).join(LIMA_INSTANCE),
    InstallLock => self.lock("install"),
    Lima => self.data("lima"),
    LimaRelease => self.data("tools/lima"),
    Limactl => self.path(Location::LimaRelease).join(zirbana_lima::Lima::PROGRAM),
    Log { name } => self.path(Location::Logs).join(format!("{name}.log")),
    Logs => self.data("logs"),
    MaintenanceLock => self.lock("prune"),
    Programs => self.program("daemons"),
    Readings => self.data("readings"),
    Revisions { project } => self.path(Location::Checkout { project }).join(".revisions"),
    Sessions => self.data("session"),
    Settings { project } => self.path(Location::Checkout { project }).join(".settings"),
    Store => self.data("store"),
    Volumes => self.data("volumes"),
    Workloads => self.data("workloads"),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn path_digest(path: &Path) -> String { hex::encode(&Sha256::digest(path.as_os_str().as_encoded_bytes()).0[..6]) }
