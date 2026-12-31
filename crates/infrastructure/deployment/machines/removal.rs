use core::fmt;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use bollard::models::{ContainerSummary, Volume};
use futures::future::{OptionFuture, join, join_all};
use itertools::{Itertools, chain};
use serde::{Deserialize, Serialize};
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Label, Project, ProjectClient, installation};
use zirbana_machine::files::Content;
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{ServiceGroup, ServiceManager};

use super::bootstrap::{cleanup_name, while_locked};
use super::daemons::service_prefix;
use crate::errors::both;
use crate::host::ownership::{NAMESPACE, labelled};
use crate::host::paths::{EngineHome, Location, RESOURCE_PREFIX};
use crate::operator::Context;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Inventory {
    pub(crate) containers: Vec<ContainerSummary>,
    pub(crate) volumes: Vec<Volume>,
}

impl Inventory {
    pub(crate) async fn read(docker: &Docker) -> Result<Self, DeploymentError> {
        let (containers, volumes) = join(docker.containers(HashMap::new()), docker.volume_inventory(HashMap::new())).await;
        let (containers, (volumes, complete)) = both(containers.map_err(DeploymentError::from), volumes.map_err(DeploymentError::from))?;
        complete.ok_or_else(|| DeploymentError::reported(FailureClass::Unavailable, "Docker could not list every volume that might share the storage"))?;
        Ok(Self { containers, volumes })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DockerCleanup {
    Absent,
    Foreign,
    Needed(BTreeSet<String>),
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Uninstall {
    pub units: BTreeSet<String>,
    pub paths: BTreeSet<PathBuf>,
    pub docker: DockerCleanup,
}

impl fmt::Display for Uninstall {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { units, paths, docker } = self;
        let parts = units.iter().map(|unit| format!("unit {unit}")).chain(paths.iter().map(|path| path.display().to_string()));
        let mut parts = parts.chain((*docker == DockerCleanup::Removed).then(|| "Docker".to_owned())).peekable();
        match parts.peek() {
            None => out.write_str("forget it, as nothing of the engine is left on it"),
            Some(_) => write!(out, "remove {} from it", parts.format(", ")),
        }?;
        match docker {
            DockerCleanup::Absent => Ok(()),
            DockerCleanup::Foreign => out.write_str(". Docker stays, as the engine did not install it"),
            DockerCleanup::Needed(consumers) => write!(out, ". Docker stays, as the server still needs it for {}", consumers.iter().format(", ")),
            DockerCleanup::Removed => out.write_str(". The images stay in /var/lib/docker and /var/lib/containerd"),
        }
    }
}

impl Uninstall {
    // --- [REVIEW]

    pub(crate) async fn observe(
        services: &ServiceManager,
        project: &Project,
        inventory: Option<&Inventory>,
        (containers, volumes): (&BTreeSet<&str>, &BTreeSet<&str>),
    ) -> Result<Self, DeploymentError> {
        let helper = Project::helper(NAMESPACE);
        let is_leaving = |container: &ContainerSummary| helper.owns(container.labels.as_ref()) || container.id.as_deref().is_some_and(|id| containers.contains(id));
        let staying = inventory.into_iter().flat_map(|inventory| &inventory.containers).filter(|container| !is_leaving(container));
        let expires =
            staying.clone().map(|container| container.labels.as_ref()).any(|labels| !project.owns(labels) && labelled(labels, Label::Time).is_some() && labelled(labels, Label::Session).is_none());
        let installed = services.observe(RESOURCE_PREFIX, &[]).await?;
        let removal = Plan::new(&services.group(&service_prefix(project)), &[], &installed)?;
        let leaving = removal.stages().flatten().map(|change| &change.service).chain(removal.interrupted()).map(|id| id.name.clone()).collect::<BTreeSet<_>>();
        let reviewing = homes(services).map(async |home| {
            let (scope, cleanup) = (home.scope(), cleanup_name(home));
            let files = installed.files.keys().filter_map(|path| services.identify(path)).filter(|(id, _)| id.scope == scope).map(|(id, _)| id.name);
            let loaded = installed.services.keys().filter(|id| id.scope == scope).map(|id| id.name.clone());
            let (timer, others): (BTreeSet<_>, BTreeSet<_>) = files.chain(loaded).filter(|name| !leaving.contains(name)).partition(|name| *name == cleanup);
            let is_needed = !others.is_empty() || expires && scope == Scope::System || is_personal(services, home).await?;
            Ok::<_, DeploymentError>(if is_needed { (BTreeSet::new(), &timer | &others, BTreeSet::new()) } else { (timer, others, present(services, project, home).await?) })
        });
        let (timers, others, paths): (Vec<_>, Vec<_>, Vec<_>) = join_all(reviewing).await.into_iter().process_results(|scopes| scopes.multiunzip())?;
        let is_ours = !services.machine.root().observe::<()>([EngineHome::System.path(Location::DockerReceipt).as_path()]).await?.is_empty();
        let consumers = staying.map(|container| {
            let name = names(container).chain(container.id.as_deref()).find(|name| !name.is_empty()).unwrap_or("without an ID or name");
            format!("container {name}")
        });
        let retained = inventory.into_iter().flat_map(|inventory| &inventory.volumes).filter(|volume| !volumes.contains(volume.name.as_str()));
        let consumers = consumers.chain(retained.map(|volume| format!("volume {}", volume.name))).chain(others.into_iter().flatten().map(|name| format!("unit {name}")));
        let docker = match (inventory, is_ours.then(|| consumers.collect::<BTreeSet<_>>())) {
            (_, Some(consumers)) if consumers.is_empty() => DockerCleanup::Removed,
            (_, Some(consumers)) => DockerCleanup::Needed(consumers),
            (Some(_), None) => DockerCleanup::Foreign,
            (None, None) => DockerCleanup::Absent,
        };
        Ok(Self { units: leaving.into_iter().chain(timers.into_iter().flatten()).collect(), paths: paths.into_iter().flatten().collect(), docker })
    }

    pub(crate) fn is_done(&self) -> bool { self.units.is_empty() && self.paths.is_empty() && self.docker != DockerCleanup::Removed }

    pub(crate) fn is_confirmed(&self, current: &Self) -> bool {
        current.units.is_subset(&self.units) && current.paths.is_subset(&self.paths) && (current.docker != DockerCleanup::Removed || self.docker == DockerCleanup::Removed)
    }

    // --- [REMOVAL]

    pub(crate) async fn complete(
        &self,
        context: &Context<'_>,
        services: &ServiceManager,
        docker: Option<&ProjectClient>,
        within: Duration,
        changed: impl FnOnce() -> DeploymentError,
    ) -> Result<(), DeploymentError> {
        let machine = &services.machine;
        let removing = async {
            let inventory = OptionFuture::from(docker.map(|docker| Inventory::read(docker))).await.transpose()?;
            let current = Self::observe(services, &context.project, inventory.as_ref(), (&BTreeSet::new(), &BTreeSet::new())).await?;
            let Self { units, paths, docker } = self.is_confirmed(&current).then_some(current).ok_or_else(changed)?;
            ServiceGroup { bound: context.run.parallel, ..services.group(&service_prefix(&context.project)) }.reconcile(&[]).await?;
            let receipt = EngineHome::System.path(Location::DockerReceipt);
            OptionFuture::from((docker == DockerCleanup::Removed).then(|| installation::remove(machine, &receipt, within))).await.transpose()?;
            for home in homes(services) {
                let (owner, cleanup) = (machine.with_privilege(home.scope().into()), Some(cleanup_name(home)).filter(|name| units.contains(name)));
                OptionFuture::from(cleanup.as_ref().map(|name| services.uninstall(name))).await.transpose()?;
                owner.place(owned(services, &context.project, home).into_iter().filter(|path| paths.contains(path)).map(|path| (path, Content::Absent))).await?;
                if present(services, &context.project, home).await?.is_empty() && !is_personal(services, home).await? {
                    let [engine, logs, store, data] = [Location::Engines, Location::Logs, Location::Store, Location::Data].map(|location| home.path(location));
                    owner.remove_empty(engine.parent().into_iter().chain([logs.as_path(), &store, &data])).await?;
                }
            }
            Ok(())
        };
        while_locked(machine, EngineHome::User(&services.home), while_locked(machine, EngineHome::System, removing)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn homes(services: &ServiceManager) -> [EngineHome<'_>; 2] { Scope::ALL.map(|scope| EngineHome::new(scope, &services.home)) }

fn owned(services: &ServiceManager, project: &Project, home: EngineHome<'_>) -> BTreeSet<PathBuf> {
    let folders = services.folders(home.scope());
    let [engine, deadlines, store] = [Location::Engines, Location::Deadlines, Location::Store].map(|location| home.path(location));
    let records = (home == EngineHome::System).then(|| store.join(project.to_string()));
    chain!([folders.programs.clone(), folders.state.clone(), engine, deadlines], records).collect()
}

async fn present(services: &ServiceManager, project: &Project, home: EngineHome<'_>) -> Result<BTreeSet<PathBuf>, DeploymentError> {
    Ok(services.machine.with_privilege(home.scope().into()).observe::<()>(owned(services, project, home).iter()).await?.into_keys().collect())
}

async fn is_personal(services: &ServiceManager, home: EngineHome<'_>) -> Result<bool, DeploymentError> {
    let EngineHome::User(_) = home else { return Ok(false) };
    let folders = [Location::Store, Location::Checkouts].map(|location| home.path(location));
    Ok(!services.machine.observe::<()>(folders.iter()).await?.is_empty())
}
