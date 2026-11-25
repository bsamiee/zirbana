//! The engine's folder on a host, and where it keeps each of its own files.
//!
//! It is `~/.zirbana` under user scope and `/var/lib/zirbana` under system scope (decision 205), read by the supervisor's files, the guest, the
//! sweep of `tend`, and the session process alike.

use std::path::{Path, PathBuf};

use zirbana_document::Scope;

/// One of the engine's own files in its folder on a host, each `name` a daemon's, `zirbana.<backend>.<environment>.<name>`.
#[derive(Debug, Clone, Copy)]
pub enum Own<'name> {
    /// The folder itself.
    Folder,
    /// A daemon's output.
    Log { name: &'name str },
    /// A daemon's variables, as systemd reads them.
    Environment { name: &'name str },
    /// The property list of a daemon whose start is `'manual'`, which no domain of launchd loads at login or boot.
    Job { name: &'name str },
    /// The folder of a daemon's uploaded binary.
    Uploads { name: &'name str },
    /// A daemon's uploaded binary, by its file's name.
    Upload { name: &'name str, file: &'name str },
    /// The engine's own copy of this version.
    Engine { version: &'name str },
    /// The renewed deadline of an expiring container, by Docker's name for it (decision 226).
    Deadline { name: &'name str },
    /// The socket the session process of this engine version listens on (decision 242).
    Session { version: &'name str },
}

/// Where the engine keeps one of its own files: in `~/.zirbana` under user scope and `/var/lib/zirbana` under system scope, on a Mac and on Linux
/// alike (decision 205).
#[must_use]
pub fn kept(scope: Scope, home: &Path, own: Own<'_>) -> PathBuf {
    let folder = match scope {
        Scope::User => home.join(".zirbana"),
        Scope::System => PathBuf::from("/var/lib/zirbana"),
    };
    match own {
        Own::Folder => folder,
        Own::Log { name } => folder.join(format!("logs/{name}.log")),
        Own::Environment { name } => folder.join(format!("daemons/{name}.env")),
        Own::Job { name } => folder.join(format!("daemons/{name}.plist")),
        Own::Uploads { name } => folder.join(format!("daemons/{name}")),
        Own::Upload { name, file } => folder.join(format!("daemons/{name}/{file}")),
        Own::Engine { version } => folder.join(format!("engine/{version}/zirbana")),
        Own::Deadline { name } => folder.join(format!("deadlines/{name}")),
        Own::Session { version } => folder.join(format!("session/{version}.sock")),
    }
}
