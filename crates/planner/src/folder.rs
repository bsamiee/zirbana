use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use zirbana_types::Scope;

use crate::docker::guest::NAME;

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

// --- [MODELS] --------------------------------------------------------------------------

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
    SessionLog,
    Deadline { id: &'name str },
    Session { version: &'name str },
    SessionLock { version: &'name str },
    FixtureLock { instance: &'name str },
    ProjectLock { project: &'name str },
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
pub fn kept(scope: Scope, home: &Path, own: Own<'_>) -> PathBuf {
    let folder = match scope {
        Scope::User => home.join(".zirbana"),
        Scope::System => PathBuf::from("/var/lib/zirbana"),
    };
    let joined = |subfolder: Subfolder| folder.join(subfolder.to_string());
    match own {
        Own::Folder => folder,
        Own::TendLock => folder.join("tend.lock"),
        Own::In(subfolder) => joined(subfolder),
        Own::Engine { version } => joined(Subfolder::Engine).join(version).join("zirbana"),
        Own::Environment { name } => joined(Subfolder::Daemons).join(format!("{name}.env")),
        Own::Job { name } => joined(Subfolder::Daemons).join(format!("{name}.plist")),
        Own::Uploads { name } => joined(Subfolder::Daemons).join(name),
        Own::Upload { name, file } => joined(Subfolder::Daemons).join(name).join(file),
        Own::Log { name } => joined(Subfolder::Logs).join(format!("{name}.log")),
        Own::SessionLog => joined(Subfolder::Logs).join("session.log"),
        Own::Deadline { id } => joined(Subfolder::Deadlines).join(id),
        Own::Session { version } => joined(Subfolder::Session).join(format!("{version}.sock")),
        Own::SessionLock { version } => joined(Subfolder::Session).join(format!("{version}.lock")),
        Own::FixtureLock { instance } => joined(Subfolder::Fixture).join(format!("{instance}.lock")),
        Own::ProjectLock { project } => joined(Subfolder::Store).join(format!("{project}.lock")),
        Own::Reading { key } => joined(Subfolder::Readings).join(key),
        Own::Snapshot { key } => joined(Subfolder::Snapshots).join(key),
        Own::Root { root } => joined(Subfolder::Roots).join(hex::encode(&Hash::hash(root.as_os_str().as_encoded_bytes())[..6])),
        Own::Guest => joined(Subfolder::Lima).join(NAME),
        Own::GuestLock => joined(Subfolder::Lima).join("start.lock"),
        Own::Limactl => joined(Subfolder::Bin).join("limactl"),
        Own::Install => joined(Subfolder::Lib).join("install.sh"),
    }
}
