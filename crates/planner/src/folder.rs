use std::path::{Path, PathBuf};

use zirbana_document::Scope;

#[derive(Debug, Clone, Copy)]
pub enum Own<'name> {
    Folder,
    Log { name: &'name str },
    Environment { name: &'name str },
    Job { name: &'name str },
    Uploads { name: &'name str },
    Upload { name: &'name str, file: &'name str },
    Engine { version: &'name str },
    Deadline { name: &'name str },
    Session { version: &'name str },
}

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
