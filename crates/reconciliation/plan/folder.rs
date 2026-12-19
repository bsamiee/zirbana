use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use zirbana_document::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Subfolder {
    Engine,
    Daemons,
    Logs,
    Deadlines,
    Session,
    Fixture,
    Store,
    Readings,
    Snapshots,
    Roots,
    Lima,
    Bin,
    Lib,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

macro_rules! product {
    () => {
        "zirbana"
    };
}

pub const SESSION: &str = "session";

pub const GUEST: &str = product!();

pub const OWN: &str = concat!(product!(), ".");

// --- [MODELS] --------------------------------------------------------------------------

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
pub enum Own<'name> {
    Folder,
    TendLock,
    In(Subfolder),
    Engine { version: &'name str },
    Environment { name: &'name str },
    Job { name: &'name str },
    Uploads { name: &'name str },
    Upload { name: &'name str, file: &'name str },
    Log { name: &'name str },
    Deadline { id: &'name str },
    Socket { version: &'name str },
    SocketLock { version: &'name str },
    SessionLock { version: &'name str },
    FixtureLock { instance: &'name str },
    ProjectLock { project: &'name str },
    ApplicationRun { container: &'name str },
    Reading { key: &'name str },
    Snapshot { key: &'name str },
    Root { root: &'name Path },
    Guest,
    GuestLock,
    Limactl,
    Install,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn kept(home: EngineHome<'_>, own: Own<'_>) -> PathBuf {
    let folder = match home {
        EngineHome::User(home) => home.join(concat!(".", product!())),
        EngineHome::System => PathBuf::from(concat!("/var/lib/", product!())),
    };
    let programs = match home {
        EngineHome::User(_) => folder.clone(),
        EngineHome::System => PathBuf::from(concat!("/usr/local/sbin/", product!())),
    };
    let joined = |subfolder: Subfolder| folder.join(subfolder.to_string());
    let run = |subfolder: Subfolder| programs.join(subfolder.to_string());
    match own {
        Own::Folder => folder,
        Own::TendLock => folder.join("tend.lock"),
        Own::In(Subfolder::Engine) => run(Subfolder::Engine),
        Own::In(
            subfolder @ (Subfolder::Daemons
            | Subfolder::Logs
            | Subfolder::Deadlines
            | Subfolder::Session
            | Subfolder::Fixture
            | Subfolder::Store
            | Subfolder::Readings
            | Subfolder::Snapshots
            | Subfolder::Roots
            | Subfolder::Lima
            | Subfolder::Bin
            | Subfolder::Lib),
        ) => joined(subfolder),
        Own::Engine { version } => run(Subfolder::Engine).join(version).join(product!()),
        Own::Environment { name } => joined(Subfolder::Daemons).join(format!("{name}.env")),
        Own::Job { name } => joined(Subfolder::Daemons).join(format!("{name}.plist")),
        Own::Uploads { name } => run(Subfolder::Daemons).join(name),
        Own::Upload { name, file } => run(Subfolder::Daemons).join(name).join(file),
        Own::Log { name } => joined(Subfolder::Logs).join(format!("{name}.log")),
        Own::Deadline { id } => joined(Subfolder::Deadlines).join(id),
        Own::Socket { version } => joined(Subfolder::Session).join(format!("{version}.sock")),
        Own::SocketLock { version } => joined(Subfolder::Session).join(format!("{version}.sock.lock")),
        Own::SessionLock { version } => joined(Subfolder::Session).join(format!("{version}.lock")),
        Own::FixtureLock { instance } => joined(Subfolder::Fixture).join(format!("{instance}.lock")),
        Own::ApplicationRun { container } => joined(Subfolder::Store).join(format!("{container}.completed")),
        Own::ProjectLock { project } => joined(Subfolder::Store).join(format!("{project}.lock")),
        Own::Reading { key } => joined(Subfolder::Readings).join(key),
        Own::Snapshot { key } => joined(Subfolder::Snapshots).join(key),
        Own::Root { root } => joined(Subfolder::Roots).join(digest(root)),
        Own::Guest => joined(Subfolder::Lima).join(GUEST),
        Own::GuestLock => joined(Subfolder::Lima).join("start.lock"),
        Own::Limactl => joined(Subfolder::Bin).join("limactl"),
        Own::Install => joined(Subfolder::Lib).join("install.sh"),
    }
}

#[must_use]
pub fn digest(path: &Path) -> String { hex::encode(&Hash::hash(path.as_os_str().as_encoded_bytes())[..6]) }
