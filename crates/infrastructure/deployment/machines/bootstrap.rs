use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use futures::future::{join, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::image::{Arch, Os};
use tokio::task;
use zirbana::names::Name;
use zirbana_filesystem::{entries, existing};
use zirbana_machine::Machine;
use zirbana_machine::facts::Platform;
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::{Logs, Period, Scope};
use zirbana_service_manager::{InstalledService, Manager, Schedule, Service, ServiceError, ServiceId, ServiceManager, Timing, Trigger};

use super::daemons::{manager, service_name};
use crate::DeploymentError;
use crate::errors::unsupported_by;
use crate::host::Host;
use crate::host::engine::Release;
use crate::host::paths::{EngineHome, Location, RESOURCE_PREFIX, SESSION_NAME, path_digest};

// --- [VALUES] --------------------------------------------------------------------------

const CLEANUP: &str = "prune.";

pub(crate) const DOCKER: &str = "docker";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Destination {
    pub(crate) home: PathBuf,
    pub(crate) architecture: Arch,
}

impl Destination {
    pub(crate) async fn read(machine: &Machine, target: &Name) -> Result<Self, DeploymentError> {
        let (home, platform) = tokio::join!(machine.home(), Platform::observe(machine));
        let (home, Platform { operating_system, architecture, .. }) = (home?, platform?);
        (operating_system == Os::Linux).then_some(Self { home, architecture }).ok_or_else(|| unsupported_by(target, format!("needs Linux, got {operating_system}")))
    }
}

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
        let (is_installed, timer) = join(release.is_installed(&machine, home), services.plan(&name, &timer)).await;
        Ok(Self { scope, engine: (!is_installed.map_err(ServiceError::from)?).then(|| release.version.clone()), timer: timer? })
    }

    fn is_current(&self) -> bool { self.engine.is_none() && self.timer.changes().next().is_none() && self.timer.interrupted().next().is_none() }
}

#[derive(Debug, Default)]
pub struct EngineFiles {
    pub engines: BTreeMap<String, PathBuf>,
    pub current: Option<PathBuf>,
    pub services: Vec<InstalledService>,
}

impl EngineFiles {
    async fn observe(home: EngineHome<'_>) -> Result<Self, NEVec<ServiceError>> {
        let supervised = home.services();
        let (listed, installed) = join(entries(home.path(Location::Engines)), supervised.installed(RESOURCE_PREFIX, home.scope())).await;
        let folders = listed.map_err(ServiceError::from)?.into_iter().filter(|(path, metadata)| metadata.is_dir() && path.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
        let engines = folders.filter_map(|(path, _)| path.file_name()?.to_str().map(|version| (version.to_owned(), home.path(Location::Engine { version })))).collect::<BTreeMap<_, _>>();
        let current = fs_err::read_link(home.path(Location::CurrentVersion)).ok().and_then(|version| engines.get(version.to_str()?).cloned());
        Ok(Self { engines, current, services: installed? })
    }

    #[must_use]
    pub fn unused(&self, home: EngineHome<'_>) -> BTreeSet<String> {
        let Self { engines, current, services } = self;
        let is_readable = services.iter().all(|service| service.command.is_some());
        let words = services.iter().filter_map(|service| service.command.as_ref()).flatten().map(Path::new).collect::<BTreeSet<_>>();
        let uses_current = words.contains(engine_path(home).as_path());
        let selected = current.as_deref().filter(|_| uses_current);
        let is_known = is_readable && (!uses_current || selected.is_some());
        engines.iter().filter(|(_, engine)| is_known && !words.contains(engine.as_path()) && selected != Some(engine.as_path())).map(|(version, _)| version.clone()).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn engine_path(home: EngineHome<'_>) -> PathBuf { home.path(Location::CurrentEngine) }

pub(crate) fn cleanup_name(home: EngineHome<'_>) -> String { service_name(&format!("{CLEANUP}{}", path_digest(&home.path(Location::Data)))) }

pub(crate) fn is_cleanup(service: &str) -> bool { service.starts_with(&service_name(CLEANUP)) }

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
        trigger: Trigger::Schedule { schedule: Schedule { timing: Timing::Interval(INTERVAL), within: INTERVAL.into() }, .. },
        background: true,
        ..
    })
}

pub(crate) async fn installations(host: &Host, scopes: &BTreeSet<Scope>) -> Result<Vec<Installation>, DeploymentError> {
    if scopes.is_empty() {
        return Ok(Vec::new());
    }
    let (services, release) = (manager(Machine::LOCAL, &host.home), host.engine.own_release().await?);
    DeploymentError::collected(join_all(scopes.iter().map(async |&scope| Ok(Installation::observe(&services, &release, scope).await?))).await)
}

pub(crate) async fn while_locked<T>(machine: &Machine, home: EngineHome<'_>, work: impl Future<Output = Result<T, DeploymentError>>) -> Result<T, DeploymentError> {
    machine.with_privilege(home.scope().into()).while_locked(&home.path(Location::InstallLock), work, DeploymentError::from).await
}

pub(crate) async fn install(services: &ServiceManager, release: &Release, scopes: &BTreeSet<Scope>) -> Result<(), DeploymentError> {
    let installing = stream::iter(scopes).map(Ok).try_for_each(async |&scope| {
        if Installation::observe(services, release, scope).await?.is_current() {
            return Ok(());
        }
        let home = EngineHome::new(scope, &services.home);
        let placing = async {
            release.install(&services.machine.with_privilege(scope.into()), home).await?;
            Ok(services.reconcile(&cleanup_name(home), &[timer(home, services.manager)?], |_| true, NonZero::<usize>::MIN).await?)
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
