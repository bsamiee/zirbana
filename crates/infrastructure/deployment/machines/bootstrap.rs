use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use futures::future::join;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::image::{Arch, Os};
use tokio::task;
use zirbana::names::Name;
use zirbana_docker::Docker;
use zirbana_filesystem::{entries, existing};
use zirbana_machine::Machine;
use zirbana_machine::facts::Platform;
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::{Logs, Manager, Period, Scope};
use zirbana_service_manager::{InstalledService, Service, ServiceError, ServiceId, ServiceManager, Timing, Trigger};
use zirbana_ssh::Client;

use super::daemons::{manager, service_name};
use crate::DeploymentError;
use crate::host::Host;
use crate::host::engine::Release;
use crate::host::paths::{EngineHome, Location, RESOURCE_PREFIX, SESSION_NAME, path_digest};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DOCKER: &str = "docker";

const CLEANUP: &str = "prune.";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Installation {
    pub scope: Scope,
    pub engine: Option<String>,
    pub timer: Plan,
}

impl Installation {
    async fn observe(services: &ServiceManager, release: &Release, scope: Scope) -> Result<Self, NEVec<ServiceError>> {
        let home = EngineHome::new(scope, &services.home);
        let (name, timer, machine) = (cleanup_name(home), [timer(home, services.manager)?], services.machine.with_privilege(scope.into()));
        let (is_installed, timer) = join(release.is_installed(&machine, home), services.group(&name).plan(&timer)).await;
        Ok(Self { scope, engine: (!is_installed.map_err(ServiceError::from)?).then(|| release.version.clone()), timer: timer? })
    }

    fn is_current(&self) -> bool { self.engine.is_none() && self.timer.is_empty() }
}

#[derive(Debug, Default)]
pub struct EngineFiles {
    pub versions: BTreeSet<String>,
    pub current: Option<String>,
    pub services: Vec<InstalledService>,
}

impl EngineFiles {
    async fn observe(home: EngineHome<'_>) -> Result<Self, NEVec<ServiceError>> {
        let supervised = home.services();
        let (listed, installed) = join(entries(home.path(Location::Engines)), supervised.installed(RESOURCE_PREFIX, home.scope())).await;
        let folders = listed.map_err(ServiceError::from)?.into_iter().filter(|(_, metadata)| metadata.is_dir());
        let versions = folders.filter_map(|(path, _)| path.file_name()?.to_str().filter(|name| !name.starts_with('.')).map(str::to_owned)).collect::<BTreeSet<_>>();
        let current = fs_err::read_link(home.path(Location::CurrentVersion)).ok().and_then(|version| versions.get(version.to_str()?).cloned());
        Ok(Self { versions, current, services: installed? })
    }

    pub fn unused(&self, home: EngineHome<'_>) -> BTreeSet<String> {
        let Self { versions, current, services } = self;
        let is_readable = services.iter().all(|service| service.command.is_some());
        let words = services.iter().filter_map(|service| service.command.as_ref()).flatten().map(Path::new).collect::<BTreeSet<_>>();
        let uses_current = words.contains(engine_path(home).as_path());
        let is_known = is_readable && (!uses_current || current.is_some());
        let is_used = |version: &String| uses_current && current.as_ref() == Some(version) || words.contains(home.path(Location::Engine { version }).as_path());
        versions.iter().filter(|&version| is_known && !is_used(version)).cloned().collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn timer(home: EngineHome<'_>, manager: Manager) -> Result<Service, ServiceError> {
    const INTERVAL: Period = Period::from_mins(15).unwrap();
    let text = |path: &Path| path.to_str().map(str::to_owned).ok_or_else(|| ServiceError::from(io::Error::new(io::ErrorKind::InvalidFilename, path.display().to_string())));
    let engine = engine_path(home);
    let selection = match home {
        EngineHome::User(folder) => vec!["--home".to_owned(), text(folder)?],
        EngineHome::System => vec!["--system".to_owned()],
    };
    Ok(Service {
        id: ServiceId::new(cleanup_name(home), home.scope()),
        program: text(&engine)?,
        arguments: iter::once("prune".to_owned()).chain(selection).collect(),
        while_exists: Some(engine),
        after: matches!((home, manager), (EngineHome::System, Manager::Systemd)).then(|| DOCKER.to_owned()).into_iter().collect(),
        trigger: Trigger::Schedule { timing: Timing::Interval(INTERVAL), within: INTERVAL.into(), .. },
        background: true,
        ..
    })
}

pub(crate) fn engine_path(home: EngineHome<'_>) -> PathBuf { home.path(Location::CurrentEngine) }
pub(crate) fn cleanup_name(home: EngineHome<'_>) -> String { service_name(&format!("{CLEANUP}{}", path_digest(&home.path(Location::Data)))) }
pub(crate) fn is_cleanup(service: &str) -> bool { service.starts_with(&service_name(CLEANUP)) }

pub(crate) async fn destination(machine: Machine, target: &Name) -> Result<(ServiceManager, Arch), DeploymentError> {
    let (home, platform) = tokio::join!(machine.home(), Platform::observe(&machine));
    let (home, Platform { operating_system, architecture, .. }) = (home?, platform?);
    (operating_system == Os::Linux).ok_or_else(|| DeploymentError::refused(target, format!("needs Linux, got {operating_system}")))?;
    Ok((manager(machine, &home), architecture))
}

pub(crate) async fn installations(host: &Host, scopes: &BTreeSet<Scope>) -> Result<Vec<Installation>, DeploymentError> {
    if scopes.is_empty() {
        return Ok(Vec::new());
    }
    let (services, release) = (manager(Machine::LOCAL, &host.home), host.engine.own_release().await?);
    DeploymentError::settled(scopes.iter().map(async |&scope| Ok(Installation::observe(&services, &release, scope).await?))).await
}

pub(crate) async fn while_locked<T>(machine: &Machine, home: EngineHome<'_>, work: impl Future<Output = Result<T, DeploymentError>>) -> Result<T, DeploymentError> {
    machine.with_privilege(home.scope().into()).while_locked(&home.path(Location::InstallLock), work).await?
}

pub(crate) async fn prepare_docker(client: Client, within: Duration) -> Result<Client, DeploymentError> {
    let machine = Machine::from(client.clone());
    let answers = async || Docker::connect(machine.clone().into())?.daemon().await;
    if answers().await.is_ok() {
        return Ok(client);
    }
    let receipt = EngineHome::System.path(Location::DockerReceipt);
    let prepared = while_locked(&machine, EngineHome::System, async { Ok(zirbana_docker::Host::prepare(machine.clone(), &receipt, within).await?) }).await?;
    Ok(prepared.client().cloned().unwrap_or(client))
}

pub(crate) async fn install(services: &ServiceManager, release: &Release, scopes: &BTreeSet<Scope>) -> Result<(), DeploymentError> {
    let installing = stream::iter(scopes).map(Ok).try_for_each(async |&scope| {
        if Installation::observe(services, release, scope).await?.is_current() {
            return Ok(());
        }
        let home = EngineHome::new(scope, &services.home);
        let placing = async {
            release.install(&services.machine.with_privilege(scope.into()), home).await?;
            Ok(services.install(&timer(home, services.manager)?).await?)
        };
        while_locked(&services.machine, home, placing).await
    });
    installing.await
}

pub(crate) async fn prune(home: EngineHome<'_>) -> Result<(BTreeSet<String>, Vec<DeploymentError>), DeploymentError> {
    let pruning = async {
        let (unused, services) = (EngineFiles::observe(home).await?.unused(home), home.services());
        let (folder, session) = (home.path(Location::Engines), home.path(Location::Log { name: SESSION_NAME }));
        let removing = task::spawn_blocking(move || {
            let (removed, failed): (BTreeSet<_>, Vec<_>) = unused.into_iter().map(|version| existing(fs_err::remove_dir_all(folder.join(&version))).map(|_| version)).partition_result();
            (removed, failed.into_iter().chain(Logs::default().rotate(&session).err()).collect::<Vec<_>>())
        });
        let (removed, rotated) = join(removing, services.rotate_logs(RESOURCE_PREFIX, home.scope())).await;
        let (engines, failed) = removed.map_err(io::Error::from)?;
        Ok((engines, failed.into_iter().map(DeploymentError::from).chain(rotated.err().map(DeploymentError::from)).collect()))
    };
    while_locked(&Machine::LOCAL, home, pruning).await
}
