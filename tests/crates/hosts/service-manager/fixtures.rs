use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde_json::Value;
use zirbana_machine::Machine;
use zirbana_service_manager::{Attempts, File, FileKind, Folders, Limits, Manager, Restart, Scope, Service, ServiceId, ServiceManager, Start, Stop};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const PREFIX: &str = "example.";

pub(super) const SYNC: &str = "example.sync";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) const fn home(manager: Manager) -> &'static str {
    match manager {
        Manager::Launchd => "/Users/dev",
        Manager::Systemd => "/home/dev",
    }
}

pub(super) fn services(manager: Manager, home: &Path) -> ServiceManager {
    let folders = |root: PathBuf| Folders { state: root.join("services"), programs: root.join("programs"), logs: root.join("logs"), working: root };
    ServiceManager { manager, ..ServiceManager::new(Machine::Local, home.to_owned(), folders(home.join(".example")), folders(PathBuf::from("/var/lib/example"))) }
}

pub(super) fn service(name: &str, scope: Scope, command: &[&str]) -> Service {
    let (program, arguments) = command.split_first().map_or((String::new(), Vec::new()), |(program, arguments)| ((*program).to_owned(), arguments.iter().map(|word| (*word).to_owned()).collect()));
    Service {
        id: ServiceId::new(format!("{PREFIX}{name}"), scope),
        program,
        arguments,
        upload: None,
        environment: BTreeMap::new(),
        working_directory: None,
        user: None,
        limits: Limits::default(),
        after: BTreeSet::new(),
        start: match scope {
            Scope::User => Start::Login,
            Scope::System => Start::Boot,
        },
        restart: Restart::OnFailure,
        attempts: Attempts::Unlimited,
        readiness: None,
        stop: Stop { signal: None, within: Duration::from_secs(10) },
    }
}

pub(super) fn sync() -> Service { service("sync", Scope::User, &["/opt/sync/sync", "--watch"]) }

pub(super) fn sections(unit: &str) -> Result<BTreeMap<&str, Vec<&str>>, Box<dyn Error>> {
    let sections = unit.trim_start_matches('[').split("\n[").map(|section| section.split_once("]\n").ok_or("expected a section header")).collect::<Result<Vec<_>, _>>()?;
    Ok(sections.into_iter().map(|(name, directives)| (name, directives.lines().filter(|line| !line.is_empty()).sorted_unstable().collect())).collect())
}

pub(super) fn unit(files: &BTreeMap<PathBuf, File>, path: &Path) -> Result<String, Box<dyn Error>> { Ok(String::from_utf8(files.get(path).ok_or("the unit was not written")?.bytes.clone())?) }

pub(super) fn property_list(files: &BTreeMap<PathBuf, File>, path: &str) -> Result<Value, Box<dyn Error>> {
    assert_eq!(files.iter().map(|(target, file)| (target.as_path(), file.kind)).collect::<Vec<_>>(), [(Path::new(path), FileKind::PropertyList)], "launchd reads one file for a service");
    let list = files.values().next().ok_or("no property list was written")?;
    Ok(serde_json::to_value(plist::from_bytes::<plist::Dictionary>(&list.bytes)?)?)
}
