use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde_json::Value;
use zirbana_machine::Machine;
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::{Attempts, Limits, Restart, Scope, Start, Stop};
use zirbana_service_manager::{Folders, Manager, Service, ServiceId, ServiceManager};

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
        logs: None,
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

pub(super) fn unit(files: &BTreeMap<PathBuf, Entry>, path: &Path) -> Result<String, Box<dyn Error>> {
    let Some(Entry::File(bytes)) = files.get(path) else { return Err("the unit was not written".into()) };
    Ok(String::from_utf8(bytes.clone())?)
}

pub(super) fn property_list(files: &BTreeMap<PathBuf, Entry>, path: &str) -> Result<Value, Box<dyn Error>> {
    assert_eq!(files.keys().map(PathBuf::as_path).collect::<Vec<_>>(), [Path::new(path)], "launchd reads one file for a service");
    Ok(serde_json::to_value(plist::from_bytes::<plist::Dictionary>(unit(files, Path::new(path))?.as_bytes())?)?)
}
