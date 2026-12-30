use core::{error::Error, num::NonZero, time::Duration};
use std::path::PathBuf;

use zirbana_machine::Machine;
use zirbana_service_manager::supervision::{Period, Restart, Scope, Stop};
use zirbana_service_manager::{Folders, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceManager, Timing, Trigger};

use crate::fixtures::{PREFIX, first};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) const HOURLY: Schedule = Schedule { timing: Timing::Interval(Period::from_mins(60).unwrap()), within: Duration::from_mins(5) };

pub(super) const PARALLEL: NonZero<usize> = NonZero::new(4).unwrap();

pub(super) async fn manager(machine: Machine) -> Result<ServiceManager, Box<dyn Error>> {
    let home = machine.home().await?;
    let folders = |root: PathBuf| Folders { state: root.join("services"), programs: root.join("programs"), logs: root.join("logs"), working: root };
    machine.with_privilege(Scope::User.into()).exec(["mkdir", "-p", "/tmp/example"]).await?;
    Ok(ServiceManager::new(machine, home.clone(), folders(home), folders(PathBuf::from("/var/lib"))))
}

pub(super) fn sleeper(name: &str, scope: Scope, seconds: &str) -> Service {
    Service {
        id: ServiceId::new(format!("{PREFIX}{name}"), scope),
        program: "/usr/bin/sleep".to_owned(),
        arguments: vec![seconds.to_owned()],
        working_directory: Some(PathBuf::from("/tmp")),
        trigger: Trigger::Continuous { restart: Restart::Always, .. },
        stop: Stop { signal: None, within: Duration::from_secs(5) },
        ..
    }
}

pub(super) const fn checked(readiness: Readiness) -> Trigger { Trigger::Continuous { restart: Restart::Always, readiness: Some(readiness), .. } }

pub(super) async fn changed(services: &ServiceManager, prefix: &str, declared: &[Service]) -> Result<Vec<ServiceId>, ServiceError> {
    Ok(services.plan(prefix, declared).await.map_err(first)?.changes().map(|change| change.service.clone()).collect())
}
