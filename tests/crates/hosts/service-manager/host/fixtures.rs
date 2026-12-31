use core::{error::Error, num::NonZero, time::Duration};
use std::path::PathBuf;

use nonempty_collections::NEVec;
use tokio::time::{sleep, timeout};
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::{Check, Restart, Scope, Stop};
use zirbana_service_manager::{ProcessState, Readiness, Service, ServiceError, ServiceId, ServiceManager, Trigger};
use zirbana_ssh_tests::Container;

use crate::fixtures::{PREFIX, first, folders};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) const PARALLEL: NonZero<usize> = NonZero::new(4).unwrap();

pub(super) const DEADLINE: Duration = Duration::from_secs(60);

pub(super) async fn start() -> Result<(Container, ServiceManager), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    Ok((container, manager(client.into()).await?))
}

pub(super) async fn manager(machine: Machine) -> Result<ServiceManager, Box<dyn Error>> {
    let home = machine.home().await?;
    machine.with_privilege(Scope::User.into()).exec(["mkdir", "-p", "/tmp/example"]).await?;
    Ok(ServiceManager::new(machine, home.clone(), folders(home), folders("/var/lib".into())))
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

pub(super) fn system(name: &str) -> ServiceId { ServiceId::new(format!("{PREFIX}{name}"), Scope::System) }

pub(super) const fn checked(check: Check, within: Duration) -> Trigger { Trigger::Continuous { restart: Restart::Always, readiness: Some(Readiness::Check { check, within, .. }), .. } }

pub(super) const fn unready(within: Duration) -> Trigger { checked(Check::Tcp(const { NonZero::new(9).unwrap() }), within) }

pub(super) async fn apply(services: &ServiceManager, declared: &[Service]) -> Result<(), ServiceError> { services.reconcile(PREFIX, declared, |_| true, PARALLEL).await.map_err(first) }

pub(super) async fn changed(services: &ServiceManager, prefix: &str, declared: &[Service]) -> Result<Vec<ServiceId>, ServiceError> {
    Ok(services.plan(prefix, declared).await.map_err(first)?.changes().map(|change| change.service.clone()).collect())
}

pub(super) async fn process(services: &ServiceManager, id: &ServiceId) -> Result<ProcessState, ServiceError> { Ok(services.status(id).await?.unwrap_or_default().process) }

pub(super) async fn until(is_met: impl AsyncFn() -> Result<bool, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let waiting = async {
        while !is_met().await? {
            sleep(Duration::from_millis(50)).await;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(DEADLINE, waiting).await?
}

pub(super) async fn until_started(services: &ServiceManager, id: &ServiceId, changing: impl Future<Output = Result<(), NEVec<ServiceError>>>) -> Result<ProcessState, Box<dyn Error>> {
    let former = process(services, id).await?;
    tokio::select! {
        ended = changing => return Err(format!("the change ended before its service was ready: {ended:?}").into()),
        started = until(async || Ok(process(services, id).await?.pid().is_some_and(|pid| former.pid() != Some(pid)))) => started?,
    }
    Ok(process(services, id).await?)
}

pub(super) async fn command_line(services: &ServiceManager, name: &str) -> Result<String, ServiceError> {
    match process(services, &system(name)).await? {
        ProcessState::Running { pid } => Ok(services.machine.exec(["ps", "-o", "args=", "-p", &pid.to_string()]).await.map(String::from_utf8_lossy_owned)?),
        ended @ (ProcessState::NotLoaded | ProcessState::Ended(_)) => Ok(format!("{ended:?}")),
    }
}
