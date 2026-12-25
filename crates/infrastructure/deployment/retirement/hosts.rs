use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;

use bollard::query_parameters::{ListContainersOptions, ListVolumesOptions};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Host, Label, Project};
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{self, GROUP, Installation};
use zirbana_machine::files::{Content, Placement};
use zirbana_service_manager::ServiceManager;
use zirbana_service_manager::supervision::Scope;

use super::RemovalError;
use super::discovery::Inputs;
use super::observation::Runtime;
use super::report::{DockerRemoval, Effect, Emptying, Outcome, Reason, Target};
use crate::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX};
use crate::machines::bootstrap::cleanup_name;
use crate::machines::daemons::{manager, service_prefix};
use crate::ownership::labelled;
use crate::state::Snapshot;
use crate::{DeploymentError, changes};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Departure {
    pub(super) services: BTreeMap<Name, ServiceManager>,
    pub(super) runtimes: BTreeMap<Name, Runtime>,
    pub(super) settled: Vec<Either<(Target, Effect), Outcome>>,
}

struct Remains {
    units: BTreeSet<String>,
    others: BTreeSet<String>,
    paths: BTreeSet<PathBuf>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVIEW]

impl Inputs<'_> {
    pub(super) async fn depart(&self, state: &Snapshot, reached: &BTreeMap<Name, Runtime>, is_unread: bool, bound: NonZero<usize>) -> Departure {
        let connections = self.operator.connections(&self.recorded);
        let open = async |machine: &Machine| {
            (!is_unread).ok_or_else(|| RemovalError::refused("a machine of the definition did not answer, and it can be the same server"))?;
            let client = connections.open(machine, state.into()).await?;
            let host = zirbana_machine::Machine::from(client.clone());
            let runtime = match self.runtime(Docker::connect(Host::from(&client))?, ready(Ok(BTreeSet::new())), bound).await {
                Ok(runtime) => Some(runtime),
                Err(error) => Installation::observe(&host, GROUP).await?.release.map_or(Ok(None), |_| Err(error))?,
            };
            let home = host.home().await?;
            Ok::<_, DeploymentError>((manager(host, &home), runtime))
        };
        let opened = stream::iter(self.departing()).map(async |machine| (machine.id.name(), open(machine).await)).buffered(bound.get()).collect::<Vec<_>>().await;
        let (read, lost): (Vec<_>, Vec<_>) = opened.into_iter().partition_map(|(name, opened)| match opened {
            Ok((services, runtime)) => Either::Left((name.clone(), services, runtime)),
            Err(error) => Either::Right(Either::Right(unread(name, error))),
        });
        let engines = read.iter().filter_map(|(name, _, runtime)| Some((name.clone(), runtime.as_ref()?.engine.clone()))).collect::<Vec<_>>();
        let is_known = |name: &Name, engine: &str| reached.values().any(|held| held.engine == engine) || engines.iter().any(|(other, held)| held == engine && other < name);
        let (known, standing): (Vec<_>, Vec<_>) = read.into_iter().partition(|(name, _, runtime)| runtime.as_ref().is_some_and(|runtime| is_known(name, &runtime.engine)));
        let settled = self.forgotten.iter().chain(known.iter().map(|(name, ..)| name)).map(|name| Either::Left(abandoned(name))).chain(lost).collect();
        let (services, runtimes): (BTreeMap<_, _>, Vec<_>) = standing.into_iter().map(|(name, services, runtime)| ((name.clone(), services), runtime.map(|runtime| (name, runtime)))).unzip();
        Departure { services, runtimes: runtimes.into_iter().flatten().collect(), settled }
    }

    pub(super) async fn emptying(
        &self,
        state: &Snapshot,
        (hosts, machines): (&BTreeMap<Name, ServiceManager>, &BTreeMap<Name, Runtime>),
        leaving: &[(Target, Effect)],
        kept: &[Outcome],
        emptied: &BTreeSet<String>,
    ) -> Vec<Either<(Target, Effect), Outcome>> {
        let judging = hosts.iter().map(async |(name, services)| {
            let is_here = |target: &Target| matches!(target, Target::Container { machine, .. } | Target::Network { machine, .. } if machine.name() == name);
            let staying = kept.iter().map(|outcome| &outcome.target).filter(|target| is_here(target)).collect::<Vec<_>>();
            let containers = leaving.iter().filter(|(target, _)| is_here(target)).flat_map(|(target, effect)| {
                let id = if let Target::Container { id, .. } = target { Some(id) } else { None };
                let volumes = if let Effect::Container { volumes, .. } = effect { Some(volumes) } else { None };
                id.into_iter().chain(volumes.into_iter().flatten())
            });
            let runtime = machines.get(name);
            let helpers = runtime.into_iter().flat_map(|runtime| &runtime.view.helpers);
            let gone = containers.chain(helpers).chain(emptied).map(String::as_str).collect::<BTreeSet<_>>();
            let stored = state.volumes.iter().filter(|(_, on)| *on == name).map(|(instance, _)| self.operator.project.container_name(instance)).filter(|volume| !emptied.contains(volume));
            let stored = stored.filter_map(|volume| self.owners(state, &volume)).flatten().collect::<BTreeSet<_>>();
            match staying.as_slice() {
                [] => match observe(services, &self.operator.project, runtime.map(|runtime| &runtime.docker), &gone).await {
                    Ok(found) if found.is_done() && !stored.is_empty() => Either::Right(Outcome::kept(changes::machine(name, None), Reason::Data(stored))),
                    Ok(found) => Either::Left((changes::machine(name, None).into(), Effect::Host(found))),
                    Err(error) => Either::Right(unread(name, error)),
                },
                staying => Either::Right(Outcome::kept(changes::machine(name, None), Reason::Stated(format!("{} stays, and with it the units, the engine and Docker", staying.iter().format(", "))))),
            }
        });
        join_all(judging).await
    }
}

fn abandoned(name: &Name) -> (Target, Effect) {
    let address = changes::machine(name, None);
    (address.clone().into(), Effect::Abandoned(address))
}

fn unread(name: &Name, error: DeploymentError) -> Outcome {
    let address = changes::machine(name, None);
    let reason = format!("the definition dropped it, and it was not read: {}. Run `destroy` once it answers, or forget it with `--delete {address}`", Report::new(error));
    Outcome::kept(address, Reason::Unnamed(reason))
}

// --- [OBSERVATION]

fn owned(home: EngineHome<'_>) -> BTreeSet<PathBuf> {
    let engine = home.path(Location::Directory(Directory::Engine));
    [engine.with_file_name(Directory::Daemons.to_string()), engine].into_iter().chain([Directory::Daemons, Directory::Deadlines].map(|directory| home.path(Location::Directory(directory)))).collect()
}

async fn is_personal(machine: &zirbana_machine::Machine, home: EngineHome<'_>) -> Result<bool, DeploymentError> {
    let folders = [Directory::Store, Directory::Checkouts].map(|directory| home.path(Location::Directory(directory)));
    Ok(!machine.existing(folders, home.scope().into()).await?.is_empty())
}

async fn remains(services: &ServiceManager, scope: Scope, prefix: &str, expires: bool) -> Result<Remains, DeploymentError> {
    let (machine, home) = (&services.machine, EngineHome::new(scope, &services.home));
    let cleanup = cleanup_name(home);
    let installed = services.installed(RESOURCE_PREFIX, scope).await?.into_iter().map(|held| held.service.name);
    let (timer, units): (BTreeSet<_>, BTreeSet<_>) = installed.partition(|name| *name == cleanup);
    let (units, others): (BTreeSet<_>, BTreeSet<_>) = units.into_iter().partition(|name| name.starts_with(prefix));
    let is_shared = !others.is_empty() || expires || is_personal(machine, home).await?;
    let paths = OptionFuture::from((!is_shared).then(|| machine.existing(owned(home), scope.into()))).await.transpose()?;
    Ok(Remains { units: units.into_iter().chain(timer.into_iter().filter(|_| !is_shared)).collect(), others, paths: paths.unwrap_or_default() })
}

async fn observe(services: &ServiceManager, project: &Project, docker: Option<&Docker>, leaving: &BTreeSet<&str>) -> Result<Emptying, DeploymentError> {
    let listing = docker.map(async |engine| {
        let containers = engine.api().list_containers(Some(ListContainersOptions { all: true, ..ListContainersOptions::default() }));
        tokio::join!(containers, engine.api().list_volumes(None::<ListVolumesOptions>))
    });
    let (containers, volumes) = OptionFuture::from(listing).await.unzip();
    let standing = containers.transpose()?.into_iter().flatten().filter(|held| !held.id.as_deref().is_some_and(|id| leaving.contains(id))).collect::<Vec<_>>();
    let volumes = volumes.transpose()?.and_then(|listed| listed.volumes).into_iter().flatten().map(|volume| volume.name).filter(|name| !leaving.contains(name.as_str()));
    let expires = standing.iter().map(|held| held.labels.as_ref()).any(|labels| !project.owns(labels) && labelled(labels, Label::Time).is_some() && labelled(labels, Label::Session).is_none());
    let (prefix, receipt) = (service_prefix(project), EngineHome::System.path(Location::DockerReceipt));
    let remaining = join_all(Scope::ALL.map(|scope| remains(services, scope, &prefix, expires && scope == Scope::System))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    let is_ours = !services.machine.existing([receipt], Privilege::Root).await?.is_empty();
    let (units, others, paths): (Vec<_>, Vec<_>, Vec<_>) = remaining.into_iter().map(|Remains { units, others, paths }| (units, others, paths)).multiunzip();
    let holding = standing.iter().filter_map(|held| names(held).next().map(|name| format!("container {name}")));
    let holding = holding.chain(volumes.map(|name| format!("volume {name}"))).chain(others.into_iter().flatten().map(|name| format!("unit {name}"))).collect::<BTreeSet<_>>();
    let docker = match (docker, is_ours) {
        (_, true) if holding.is_empty() => DockerRemoval::Removed,
        (_, true) => DockerRemoval::Holding(holding),
        (Some(_), false) => DockerRemoval::Found,
        (None, false) => DockerRemoval::Absent,
    };
    Ok(Emptying { units: units.into_iter().flatten().collect(), paths: paths.into_iter().flatten().collect(), docker })
}

// --- [REMOVAL]

pub(super) async fn empty(services: &ServiceManager, project: &Project, docker: Option<&Docker>, reviewed: &Emptying, within: Duration, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let machine = &services.machine;
    let absent = |paths: BTreeSet<PathBuf>| paths.into_iter().map(|path| Placement { path, content: Content::Absent }).collect::<Vec<_>>();
    let removing = async {
        let found = observe(services, project, docker, &BTreeSet::new()).await?;
        reviewed.is_confirmed(&found).ok_or(RemovalError::Drift)?;
        services.reconcile(&service_prefix(project), &[], bound).await?;
        for home in Scope::ALL.map(|scope| EngineHome::new(scope, &services.home)) {
            let cleanup = cleanup_name(home);
            OptionFuture::from(found.units.contains(&cleanup).then(|| services.reconcile(&cleanup, &[], bound))).await.transpose()?;
            machine.place(absent(&owned(home) & &found.paths), home.scope().into()).await?;
        }
        let receipt = EngineHome::System.path(Location::DockerReceipt);
        OptionFuture::from((found.docker == DockerRemoval::Removed).then(|| docker::remove(machine, &receipt, within))).await.transpose()?;
        Ok::<_, DeploymentError>(())
    };
    machine.while_locked(&EngineHome::System.path(Location::InstallLock), Privilege::Root, removing, DeploymentError::from).await?;
    for home in Scope::ALL.map(|scope| EngineHome::new(scope, &services.home)) {
        let privilege = home.scope().into();
        if machine.existing(owned(home), privilege).await?.is_empty() && !is_personal(machine, home).await? {
            machine.place(absent([Location::InstallLock, Location::MaintenanceLock].map(|lock| home.path(lock)).into()), privilege).await?;
            let engine = home.path(Location::Directory(Directory::Engine));
            let logs = home.path(Location::Directory(Directory::Logs));
            machine.remove_empty(engine.parent().into_iter().chain([logs.as_path(), &home.path(Location::Data)]), privilege).await?;
        }
    }
    Ok(())
}
