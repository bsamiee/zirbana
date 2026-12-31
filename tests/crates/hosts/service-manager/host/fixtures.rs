use core::error::Error;
use core::fmt::Debug;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::nev;
use tokio::time::{Instant, sleep};
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::supervision::{Check, Restart, Scope, Stop};
use zirbana_service_manager::{ProcessState, Readiness, Service, ServiceError, ServiceGroup, ServiceId, ServiceManager, Trigger};
use zirbana_ssh_tests::Container;

use crate::fixtures::{HOURLY, PREFIX, first, folders};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const DEADLINE: Duration = Duration::from_secs(60);

pub(super) const NOTHING: [[&str; 0]; 2] = [[]; 2];

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [HOST]

pub(super) struct Host {
    pub(super) container: Container,
    pub(super) services: ServiceManager,
}

impl Host {
    pub(super) async fn start() -> Result<Self, Box<dyn Error>> {
        let (container, client) = Container::start().await?;
        Ok(Self { container, services: manager(client.into()).await? })
    }

    pub(super) async fn login(&self) -> Result<ServiceManager, Box<dyn Error>> { Ok(manager(self.container.connect().await?.into()).await?) }

    pub(super) fn sh(&self, script: &str) -> io::Result<String> { self.container.exec(&["sh", "-ec", script]) }

    pub(super) async fn until(&self, condition: &str) -> Result<(), Box<dyn Error>> { settles(&true, async || Ok(self.sh(condition).is_ok())).await }

    // --- [CHANGES]

    pub(super) const fn group(&self) -> ServiceGroup<'_> { self.services.group(PREFIX) }

    pub(super) async fn apply(&self, declared: &[Service]) -> Result<(), ServiceError> { self.group().reconcile(declared).await.map_err(first) }

    pub(super) async fn cut(&self, group: ServiceGroup<'_>, declared: &[Service], moment: &str) -> Result<(), Box<dyn Error>> {
        tokio::select! {
            ended = group.reconcile(declared) => Err(format!("the change ended before its moment: {ended:?}").into()),
            reached = self.until(moment) => reached,
        }
    }

    // --- [PROCESSES]

    pub(super) async fn process(&self, id: &ServiceId) -> Result<ProcessState, ServiceError> { Ok(self.services.status(id).await?.unwrap_or_default().process) }

    pub(super) async fn running(&self) -> Result<BTreeMap<ServiceId, (Option<NonZero<u32>>, String)>, Box<dyn Error>> {
        let commands = self.container.exec(&["ps", "-eo", "pid=,args="])?;
        let versions = commands.lines().filter_map(|line| Some((line.trim_start().split_once(' ')?.0, line.rsplit_once(' ')?.1))).collect::<BTreeMap<_, _>>();
        let running = self.login().await?.services(PREFIX).await?.into_iter().filter_map(|(id, status)| {
            let pid = status.process.pid();
            let version = pid.and_then(|pid| versions.get(pid.to_string().as_str()).copied()).into_iter().chain(status.next.map(|_| "timer")).join(" ");
            (!version.is_empty()).then_some((id, (pid, version)))
        });
        Ok(running.collect())
    }

    pub(super) async fn since(&self, former: &BTreeMap<ServiceId, (Option<NonZero<u32>>, String)>) -> Result<Vec<(ServiceId, Option<String>)>, Box<dyn Error>> {
        let running = self.running().await?.into_iter();
        Ok(running.map(|(id, run)| if former.get(&id) == Some(&run) { (id, None) } else { (id, Some(run.1)) }).collect())
    }

    pub(super) async fn left(&self) -> Result<(Vec<PathBuf>, Vec<ServiceId>), ServiceError> {
        let observed = self.services.observe(PREFIX, &[]).await.map_err(first)?;
        let files = observed.files.into_keys().filter(|path| path.extension().is_none_or(|kind| kind != "lock"));
        Ok((files.collect(), observed.services.into_keys().collect()))
    }
}

pub(super) async fn manager(machine: Machine) -> Result<ServiceManager, MachineError> {
    let home = machine.home().await?;
    Ok(ServiceManager::new(machine, home.clone(), folders(home), folders("/var/lib".into())))
}

pub(super) fn goes_on(name: &str) -> (ServiceId, Option<String>) { (system(name), None) }

pub(super) fn runs(name: &str, version: &str) -> (ServiceId, Option<String>) { (system(name), Some(version.to_owned())) }

// --- [SERVICES]

pub(super) fn system(name: &str) -> ServiceId { ServiceId::new(format!("{PREFIX}{name}"), Scope::System) }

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

pub(super) fn scripted(name: &str, script: &str) -> Service { Service { program: "/bin/sh".to_owned(), arguments: vec!["-c".to_owned(), script.to_owned()], ..sleeper(name, Scope::System, "") } }

pub(super) fn exporting(script: &str) -> Service { Service { trigger: Trigger::Schedule { schedule: HOURLY, .. }, ..scripted("export", script) } }

pub(super) fn checked(script: &str, within: Duration) -> Trigger {
    let check = Check::Command(nev!["sh".to_owned(), "-c".to_owned(), script.to_owned()]);
    Trigger::Continuous { restart: Restart::Always, readiness: Some(Readiness::Check { check, within, .. }), .. }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn settles<T: Debug + PartialEq>(want: &T, observe: impl AsyncFn() -> Result<T, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let limit = Instant::now() + DEADLINE;
    loop {
        match observe().await? {
            reached if reached == *want => break Ok(()),
            other if Instant::now() > limit => break Err(format!("{other:?} never became {want:?}").into()),
            _ => sleep(Duration::from_millis(50)).await,
        }
    }
}

pub(super) async fn pending(group: ServiceGroup<'_>, declared: &[Service]) -> Result<[Vec<String>; 2], ServiceError> {
    let plan = group.plan(declared).await.map_err(first)?;
    Ok([plan.changes().map(|change| change.service.name.clone()).collect(), plan.interrupted().map(|id| id.name.clone()).collect()])
}
