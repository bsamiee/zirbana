use core::{error::Error, time::Duration};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde_json::Value;
use zirbana_machine::{Machine, files::Entry};
use zirbana_service_manager::supervision::{Period, Restart, Scope};
use zirbana_service_manager::{Folders, Manager, Schedule, Service, ServiceError, ServiceId, ServiceManager, Timing, Trigger};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const PREFIX: &str = "example.";

pub(super) const HOURLY: Schedule = Schedule { timing: Timing::Interval(Period::from_mins(60).unwrap()), within: Duration::from_mins(5) };

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) const fn home(manager: Manager) -> &'static str { if matches!(manager, Manager::Launchd) { "/Users/dev" } else { "/home/dev" } }

pub(super) fn folders(root: PathBuf) -> Folders { Folders { state: root.join("services"), programs: root.join("programs"), logs: root.join("logs"), working: root } }

pub(super) fn services(manager: Manager, home: &Path) -> ServiceManager {
    ServiceManager { manager, ..ServiceManager::new(Machine::LOCAL, home.to_owned(), folders(home.join(".example")), folders(PathBuf::from("/var/lib/example"))) }
}

pub(super) fn service(name: &str, scope: Scope, command: &[&str]) -> Service {
    let (program, arguments) = command.split_first().map_or((String::new(), Vec::new()), |(program, arguments)| ((*program).to_owned(), arguments.iter().map(|word| (*word).to_owned()).collect()));
    Service { id: ServiceId::new(format!("{PREFIX}{name}"), scope), program, arguments, trigger: Trigger::Continuous { restart: Restart::OnFailure, .. }, .. }
}

pub(super) fn sync() -> Service { service("sync", Scope::User, &["/opt/sync/sync", "--watch"]) }

pub(super) fn first(failures: NEVec<ServiceError>) -> ServiceError { failures.into_nonempty_iter().next().0 }

pub(super) fn unit(files: &BTreeMap<PathBuf, Entry>, path: &Path) -> Result<String, Box<dyn Error>> {
    let Some(Entry::File(bytes)) = files.get(path) else { return Err("the unit was not written".into()) };
    Ok(String::from_utf8(bytes.clone())?)
}

pub(super) fn property_list(files: &BTreeMap<PathBuf, Entry>, path: &str) -> Result<Value, Box<dyn Error>> {
    assert_eq!(files.keys().map(PathBuf::as_path).collect::<Vec<_>>(), [Path::new(path)], "launchd reads one file for a service");
    Ok(serde_json::to_value(plist::from_bytes::<plist::Dictionary>(unit(files, Path::new(path))?.as_bytes())?)?)
}
