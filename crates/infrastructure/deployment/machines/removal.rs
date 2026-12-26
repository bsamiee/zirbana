use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::PathBuf;

use bollard::query_parameters::{ListContainersOptions, ListVolumesOptions};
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
use crate::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX};
use crate::ownership::labelled;

// --- [TYPES] ---------------------------------------------------------------------------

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
        let removed = removed.chain((*docker == DockerStanding::Removed).then(|| "Docker".to_owned())).join(", ");
        match removed.as_str() {
            "" => out.write_str("forget it, as nothing of the engine is left on it"),
            removed => write!(out, "remove {removed} from it"),
        }?;
        match docker {
            DockerStanding::Absent => Ok(()),
            DockerStanding::Found => out.write_str(". Docker stays, as the engine did not install it"),
            DockerStanding::Holding(held) => write!(out, ". Docker stays, as the server still needs it for {}", held.iter().format(", ")),
            DockerStanding::Removed => out.write_str(". The images stay in /var/lib/docker and /var/lib/containerd"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVIEW]

impl Emptying {
    pub(crate) async fn observe(services: &ServiceManager, project: &Project, docker: Option<&Docker>, leaving: &BTreeSet<&str>) -> Result<Self, DeploymentError> {
        let (containers, volumes) = match docker {
            None => (Vec::new(), Vec::new()),
            Some(engine) => {
                let every = ListContainersOptions { all: true, ..ListContainersOptions::default() };
                let (containers, volumes) = join(engine.api().list_containers(Some(every)), engine.api().list_volumes(None::<ListVolumesOptions>)).await;
                (containers?, volumes?.volumes.unwrap_or_default())
            }
        };
        let standing = containers.into_iter().filter(|held| held.id.as_deref().is_none_or(|id| !leaving.contains(id))).collect::<Vec<_>>();
        let expires = standing.iter().map(|held| held.labels.as_ref()).any(|labels| !project.owns(labels) && labelled(labels, Label::Time).is_some() && labelled(labels, Label::Session).is_none());
        let prefix = service_prefix(project);
        let remaining = join_all(Scope::ALL.map(|scope| remains(services, scope, &prefix, expires && scope == Scope::System))).await;
        let (units, others, paths): (Vec<_>, Vec<_>, Vec<_>) = remaining.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().multiunzip();
        let is_ours = !services.machine.existing([EngineHome::System.path(Location::DockerReceipt).as_path()], Privilege::Root).await?.is_empty();
        let holding = standing.iter().filter_map(|held| names(held).next().map(|name| format!("container {name}")));
        let holding = holding.chain(volumes.into_iter().filter(|volume| !leaving.contains(volume.name.as_str())).map(|volume| format!("volume {}", volume.name)));
        let holding = holding.chain(others.into_iter().flatten().map(|name| format!("unit {name}"))).collect::<BTreeSet<_>>();
        let docker = match (docker, is_ours) {
            (_, true) if holding.is_empty() => DockerStanding::Removed,
            (_, true) => DockerStanding::Holding(holding),
            (Some(_), false) => DockerStanding::Found,
            (None, false) => DockerStanding::Absent,
        };
        Ok(Self { units: units.into_iter().flatten().collect(), paths: paths.into_iter().flatten().collect(), docker })
    }

    pub(crate) fn is_done(&self) -> bool { self.units.is_empty() && self.paths.is_empty() && self.docker != DockerStanding::Removed }

    pub(crate) fn is_confirmed(&self, found: &Self) -> bool {
        found.units.is_subset(&self.units) && found.paths.is_subset(&self.paths) && (found.docker != DockerStanding::Removed || self.docker == DockerStanding::Removed)
    }
}

fn owned(services: &ServiceManager, scope: Scope) -> BTreeSet<PathBuf> {
    let (home, folders) = (EngineHome::new(scope, &services.home), services.folders(scope));
    let [engine, deadlines] = [Directory::Engine, Directory::Deadlines].map(|directory| home.path(Location::Directory(directory)));
    [folders.programs.clone(), folders.state.clone(), engine, deadlines].into()
}

async fn is_personal(services: &ServiceManager, scope: Scope) -> Result<bool, DeploymentError> {
    let folders = [Directory::Store, Directory::Checkouts].map(|directory| EngineHome::new(scope, &services.home).path(Location::Directory(directory)));
    Ok(!services.machine.existing(folders.iter().map(PathBuf::as_path), scope.into()).await?.is_empty())
}

async fn remains(services: &ServiceManager, scope: Scope, prefix: &str, expires: bool) -> Result<(BTreeSet<String>, BTreeSet<String>, BTreeSet<PathBuf>), DeploymentError> {
    let cleanup = cleanup_name(EngineHome::new(scope, &services.home));
    let installed = services.installed(RESOURCE_PREFIX, scope).await?.into_iter().map(|held| held.service.name);
    let (mut units, mut others): (BTreeSet<_>, BTreeSet<_>) = installed.partition(|name| name.starts_with(prefix));
    let timer = others.take(&cleanup);
    if !others.is_empty() || expires || is_personal(services, scope).await? {
        return Ok((units, others, BTreeSet::new()));
    }
    units.extend(timer);
    Ok((units, others, services.machine.existing(owned(services, scope).iter().map(PathBuf::as_path), scope.into()).await?))
}

// --- [REMOVAL]

impl Emptying {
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
            let found = Self::observe(services, project, docker, &BTreeSet::new()).await?;
            self.is_confirmed(&found).ok_or_else(changed)?;
            services.reconcile(&service_prefix(project), &[], bound).await?;
            let settings = [zirbana::daemon::COLLECTOR, zirbana::daemon::MONITOR].map(|duty| crate::worker::settings_path(project, duty));
            machine.place(absent(settings), Privilege::Root).await?;
            for scope in Scope::ALL {
                let cleanup = cleanup_name(EngineHome::new(scope, &services.home));
                OptionFuture::from(found.units.contains(&cleanup).then(|| services.reconcile(&cleanup, &[], bound))).await.transpose()?;
                machine.place(absent(&owned(services, scope) & &found.paths), scope.into()).await?;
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

fn absent(paths: impl IntoIterator<Item = PathBuf>) -> Vec<Placement> { paths.into_iter().map(|path| Placement { path, content: Content::Absent }).collect() }
