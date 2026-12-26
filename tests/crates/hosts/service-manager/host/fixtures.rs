use core::{error::Error, num::NonZero, time::Duration};
use std::path::PathBuf;

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use zirbana_machine::Machine;
use zirbana_service_manager::plan::{Action, Plan};
use zirbana_service_manager::supervision::{Period, Restart, Scope, Stop};
use zirbana_service_manager::{Folders, Schedule, Service, ServiceError, ServiceId, ServiceManager, Timing};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) const PREFIX: &str = "example.";

pub(super) const HOURLY: Schedule = Schedule { timing: Timing::Interval(Period::from_mins(60).unwrap()), within: Duration::from_mins(5) };

pub(super) const PARALLEL: NonZero<usize> = NonZero::new(4).unwrap();

pub(super) async fn manager(machine: Machine) -> Result<ServiceManager, Box<dyn Error>> {
    let home = machine.home().await?;
    let folders = |root: PathBuf| Folders { state: root.join("services"), programs: root.join("programs"), logs: root.join("logs"), working: root };
    machine.exec(["mkdir", "-p", "/tmp/example"], b"", Scope::User.into()).await?;
    Ok(ServiceManager::new(machine, home.clone(), folders(home), folders(PathBuf::from("/var/lib"))))
}

pub(super) fn sleeper(name: &str, scope: Scope, seconds: &str) -> Service {
    Service {
        id: ServiceId::new(format!("{PREFIX}{name}"), scope),
        program: "/usr/bin/sleep".to_owned(),
        arguments: vec![seconds.to_owned()],
        working_directory: Some(PathBuf::from("/tmp")),
        restart: Restart::Always,
        stop: Stop { signal: None, within: Duration::from_secs(5) },
        ..
    }
}

pub(super) fn first(failures: NEVec<ServiceError>) -> ServiceError { failures.into_nonempty_iter().next().0 }

pub(super) fn actions(plan: &Plan) -> Vec<Action> { plan.stages().flatten().map(|change| change.action.clone()).collect() }
