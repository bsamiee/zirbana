use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use bollard::models::{ContainerSummary, Volume};
use futures::future::{OptionFuture, join, join_all};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Label, Project};
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker;
use zirbana_machine::files::{Content, Placement};
use zirbana_service_manager::ServiceManager;
use zirbana_service_manager::supervision::Scope;

use super::bootstrap::cleanup_name;
use super::daemons::service_prefix;
use crate::DeploymentError;
use crate::errors::both;
use crate::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX};
use crate::ownership::labelled;
use crate::retirement::RemovalError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Inventory {
    pub(crate) containers: Vec<ContainerSummary>,
    pub(crate) volumes: Vec<Volume>,
}

impl Inventory {
    pub(crate) async fn read(docker: &Docker) -> Result<Self, DeploymentError> {
        let (containers, volumes) = join(docker.containers(HashMap::new()), docker.volume_inventory(HashMap::new())).await;
        let (containers, (volumes, complete)) = both(containers.map_err(DeploymentError::from), volumes.map_err(DeploymentError::from))?;
        complete.ok_or_else(|| RemovalError::refused("Docker could not list every volume that might share the storage"))?;
        Ok(Self { containers, volumes })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DockerStanding {
    Absent,
    Found,
    Holding(BTreeSet<String>),
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Emptying {
    pub units: BTreeSet<String>,
    pub paths: BTreeSet<PathBuf>,
    pub docker: DockerStanding,
}

impl fmt::Display for Emptying {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { units, paths, docker } = self;
        let removed = units.iter().map(|unit| format!("unit {unit}")).chain(paths.iter().map(|path| path.display().to_string()));
        let mut removed = removed.chain((*docker == DockerStanding::Removed).then(|| "Docker".to_owned())).peekable();
        match removed.peek() {
            None => out.write_str("forget it, as nothing of the engine is left on it"),
            Some(_) => write!(out, "remove {} from it", removed.format(", ")),
        }?;
        match docker {
            DockerStanding::Absent => Ok(()),
            DockerStanding::Found => out.write_str(". Docker stays, as the engine did not install it"),
            DockerStanding::Holding(held) => write!(out, ". Docker stays, as the server still needs it for {}", held.iter().format(", ")),
            DockerStanding::Removed => out.write_str(". The images stay in /var/lib/docker and /var/lib/containerd"),
        }
    }
}

impl Emptying {
    // --- [REVIEW]

    pub(crate) async fn observe(services: &ServiceManager, project: &Project, docker: Option<&Docker>, (containers, volumes): (&BTreeSet<&str>, &BTreeSet<&str>)) -> Result<Self, DeploymentError> {
        let inventory = OptionFuture::from(docker.map(Inventory::read)).await.transpose()?;
        let standing = inventory.iter().flat_map(|held| &held.containers).filter(|held| held.id.as_deref().is_none_or(|id| id.is_empty() || !containers.contains(id)));
        let expires = standing.clone().map(|held| held.labels.as_ref()).any(|labels| !project.owns(labels) && labelled(labels, Label::Time).is_some() && labelled(labels, Label::Session).is_none());
        let installed = services.observe(RESOURCE_PREFIX, &[]).await?;
        let removing = services.plan(&service_prefix(project), &[], &installed)?;
        let mut units = removing.stages().flatten().map(|change| &change.service).chain(removing.interrupted()).map(|id| id.name.clone()).collect::<BTreeSet<_>>();
        let remaining = Scope::ALL.map(|scope| {
            let files = installed.files.keys().filter_map(|path| services.identify(scope, path).map(|(id, _)| id.name));
            let loaded = installed.services.keys().filter(|id| id.scope == scope).map(|id| id.name.clone());
            let others = files.chain(loaded).filter(|name| !units.contains(name)).collect();
            remains(services, scope, others, expires && scope == Scope::System)
        });
        let (timers, others, paths): (Vec<_>, Vec<_>, Vec<_>) = join_all(remaining).await.into_iter().process_results(|scopes| scopes.multiunzip())?;
        units.extend(timers.into_iter().flatten());
        let is_ours = !services.machine.existing([EngineHome::System.path(Location::DockerReceipt).as_path()], Privilege::Root).await?.is_empty();
        let holding = standing.map(|held| {
            let name = names(held).chain(held.id.as_deref()).find(|name| !name.is_empty()).unwrap_or("without an ID or name");
            format!("container {name}")
        });
        let retained = inventory.iter().flat_map(|held| &held.volumes).filter(|volume| !volumes.contains(volume.name.as_str()));
        let holding = holding.chain(retained.map(|volume| format!("volume {}", volume.name)));
        let holding = holding.chain(others.into_iter().flatten().map(|name| format!("unit {name}")));
        let docker = match (docker, is_ours.then(|| holding.collect::<BTreeSet<_>>())) {
            (_, Some(consumers)) if consumers.is_empty() => DockerStanding::Removed,
            (_, Some(consumers)) => DockerStanding::Holding(consumers),
            (Some(_), None) => DockerStanding::Found,
            (None, None) => DockerStanding::Absent,
        };
        Ok(Self { units, paths: paths.into_iter().flatten().collect(), docker })
    }

    pub(crate) fn is_done(&self) -> bool { self.units.is_empty() && self.paths.is_empty() && self.docker != DockerStanding::Removed }

    pub(crate) fn is_confirmed(&self, found: &Self) -> bool {
        found.units.is_subset(&self.units) && found.paths.is_subset(&self.paths) && (found.docker != DockerStanding::Removed || self.docker == DockerStanding::Removed)
    }

    // --- [REMOVAL]

    pub(crate) async fn complete(
        &self,
        changed: impl FnOnce() -> DeploymentError,
        services: &ServiceManager,
        project: &Project,
        docker: Option<&Docker>,
        within: Duration,
        bound: NonZero<usize>,
    ) -> Result<(), DeploymentError> {
        let machine = &services.machine;
        let removing = async {
            let found = Self::observe(services, project, docker, (&BTreeSet::new(), &BTreeSet::new())).await?;
            self.is_confirmed(&found).ok_or_else(changed)?;
            services.reconcile(&service_prefix(project), &[], bound).await?;
            let settings = [zirbana::daemon::COLLECTOR, zirbana::daemon::MONITOR].map(|duty| crate::worker::settings_path(project, duty));
            machine.place(absent(settings), Privilege::Root).await?;
            for scope in Scope::ALL {
                let cleanup = cleanup_name(EngineHome::new(scope, &services.home));
                OptionFuture::from(found.units.contains(&cleanup).then(|| services.reconcile(&cleanup, &[], bound))).await.transpose()?;
                let paths = owned(services, scope).into_iter().filter(|path| found.paths.contains(path));
                machine.place(absent(paths), scope.into()).await?;
            }
            let receipt = EngineHome::System.path(Location::DockerReceipt);
            OptionFuture::from((found.docker == DockerStanding::Removed).then(|| docker::remove(machine, &receipt, within))).await.transpose()?;
            Ok::<_, DeploymentError>(())
        };
        let (system, user) = (EngineHome::System.path(Location::InstallLock), EngineHome::User(&services.home).path(Location::InstallLock));
        let locked = machine.while_locked(&system, Privilege::Root, removing, DeploymentError::from);
        machine.while_locked(&user, Privilege::User, locked, DeploymentError::from).await?;
        for scope in Scope::ALL {
            if machine.existing(owned(services, scope).iter().map(PathBuf::as_path), scope.into()).await?.is_empty() && !is_personal(services, scope).await? {
                let home = EngineHome::new(scope, &services.home);
                machine.place(absent([Location::InstallLock, Location::MaintenanceLock].map(|lock| home.path(lock))), scope.into()).await?;
                let [engine, logs, data] = [Location::Directory(Directory::Engine), Location::Directory(Directory::Logs), Location::Data].map(|location| home.path(location));
                machine.remove_empty(engine.parent().into_iter().chain([logs.as_path(), &data]), scope.into()).await?;
            }
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn owned(services: &ServiceManager, scope: Scope) -> BTreeSet<PathBuf> {
    let (home, folders) = (EngineHome::new(scope, &services.home), services.folders(scope));
    let [engine, deadlines] = [Directory::Engine, Directory::Deadlines].map(|directory| home.path(Location::Directory(directory)));
    [folders.programs.clone(), folders.state.clone(), engine, deadlines].into()
}

async fn is_personal(services: &ServiceManager, scope: Scope) -> Result<bool, DeploymentError> {
    let Scope::User = scope else { return Ok(false) };
    let folders = [Directory::Store, Directory::Checkouts].map(|directory| EngineHome::User(&services.home).path(Location::Directory(directory)));
    Ok(!services.machine.existing(folders.iter().map(PathBuf::as_path), Privilege::User).await?.is_empty())
}

async fn remains(services: &ServiceManager, scope: Scope, mut others: BTreeSet<String>, expires: bool) -> Result<(Option<String>, BTreeSet<String>, BTreeSet<PathBuf>), DeploymentError> {
    let cleanup = cleanup_name(EngineHome::new(scope, &services.home));
    if expires || others.iter().any(|name| *name != cleanup) || is_personal(services, scope).await? {
        return Ok((None, others, BTreeSet::new()));
    }
    Ok((others.take(&cleanup), others, services.machine.existing(owned(services, scope).iter().map(PathBuf::as_path), scope.into()).await?))
}

fn absent(paths: impl IntoIterator<Item = PathBuf>) -> Vec<Placement> { paths.into_iter().map(|path| Placement { path, content: Content::Absent }).collect() }
