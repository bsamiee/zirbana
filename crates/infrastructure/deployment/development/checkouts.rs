use core::{future::ready, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::{io, os::unix::fs::MetadataExt};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryFutureExt, stream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use tokio::task;
use tokio_util::sync::CancellationToken;
use zirbana::{literal, reference::LOCAL};
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::{Docker, DockerError, Label, Project, projects::plan::Plan};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_filesystem::replacement::{Content, Placement, place};
use zirbana_state::{Holder, Scope, StateFailure};

use super::cleanup::{entries, remembered, services, vacant};
use super::{guest, sessions};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, released};
use crate::machines::daemons::service_prefix;
use crate::ownership::{NAMESPACE, labelled};
use crate::state::{Claim, ClaimStore, Snapshot};
use crate::{DeploymentError, application::image::discard_unneeded};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Checkout {
    pub folder: OsString,
    pub disk: Option<OsString>,
    pub docker: Option<CheckoutDocker>,
    pub guest: Option<zirbana::local::Docker>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckoutDocker {
    pub daemon: String,
    pub socket: PathBuf,
}

#[derive(Debug, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("checkout {} uses Docker engine {} at {} in place of {former}\n", folder.display(), docker.daemon, docker.socket.display())]
pub struct Rebound {
    pub folder: PathBuf,
    pub former: String,
    pub docker: CheckoutDocker,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CheckoutError {
    #[error("checkout `{0}` uses Docker engine `{expected}`, last reached at `{1}`. Found instead: {observed}. \
        Start the engine, or select its socket with DOCKER_HOST. If it was reset or removed, `zirbana rebind {expected} --folder '{0}'` gives up its data", .root.display(), .socket.display())]
    Daemon { root: PathBuf, expected: String, socket: PathBuf, observed: String },
    #[error("Docker engine `{}` answers at `{}` and still holds {objects} of checkout `{}`. \
        Select that socket with DOCKER_HOST to keep the data, or remove these objects there first", .docker.daemon, .docker.socket.display(), .root.display())]
    Held { root: PathBuf, docker: CheckoutDocker, objects: String },
    #[error("no readable record binds checkout `{}` to Docker engine `{engine}`", .root.display())]
    Unbound { root: PathBuf, engine: String },
    #[error("the Docker engine for checkout `{}` did not report its native ID. Select a socket reporting an ID before changing Docker workloads", .root.display())]
    Identity { root: PathBuf },
    #[error("incomplete Docker volume list for `{}`. Records remain at `{}`. Repeat the command once its engine lists them all", .root.display(), .records.display())]
    Volumes { root: PathBuf, records: PathBuf },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OWNERSHIP]

impl CheckoutDocker {
    fn reached(docker: &Docker, id: Option<&str>, root: &Path) -> Result<Self, CheckoutError> {
        docker
            .host()
            .local_socket()
            .zip(id.filter(|text| !text.is_empty()))
            .map(|(socket, daemon)| Self { daemon: daemon.to_owned(), socket: socket.to_owned() })
            .ok_or_else(|| CheckoutError::Identity { root: root.to_owned() })
    }
}

impl Checkout {
    pub(crate) fn require(&self, id: Option<&str>) -> Result<(), CheckoutError> {
        let id = id.filter(|text| !text.is_empty());
        let foreign = self.docker.as_ref().filter(|held| id != Some(held.daemon.as_str()));
        foreign.map_or(Ok(()), |CheckoutDocker { daemon, socket }| {
            Err(CheckoutError::Daemon { root: PathBuf::from(&self.folder), expected: daemon.clone(), socket: socket.clone(), observed: id.unwrap_or("no engine that states its ID").to_owned() })
        })
    }

    pub(crate) fn bound(self, docker: &Docker, id: Option<&str>) -> Result<Self, CheckoutError> {
        self.require(id)?;
        let binding = CheckoutDocker::reached(docker, id, self.folder.as_ref())?;
        Ok(self.using_engine(binding, docker.host()))
    }

    fn using_engine(self, binding: CheckoutDocker, host: &zirbana_docker::Host) -> Self {
        let guest = self.guest.filter(|_| matches!(host, zirbana_docker::Host::VirtualMachine(_)));
        Self { docker: Some(binding), guest, ..self }
    }

    pub(super) async fn is_gone(&self) -> io::Result<bool> {
        let Self { folder, disk, .. } = self.clone();
        let judging = task::spawn_blocking(move || {
            let is_absent = existing(fs_err::metadata(folder))?.is_none();
            let is_mounted = |recorded: OsString| existing(mounted_at(recorded.as_ref())).map(|found| found.flatten() == Some(recorded));
            Ok::<_, io::Error>(is_absent && disk.map_or(Ok(true), is_mounted)?)
        });
        judging.await?
    }
}

fn mounted_at(folder: &Path) -> io::Result<Option<OsString>> {
    let device = fs_err::metadata(folder)?.dev();
    let within = folder.ancestors().take_while(|outer| fs_err::metadata(outer).is_ok_and(|held| held.dev() == device));
    Ok(within.last().filter(|top| top.parent().is_some()).map(|top| top.as_os_str().to_owned()))
}

pub(crate) async fn locked(home: EngineHome<'_>, project: &str) -> io::Result<Lock> { Lock::acquire_async(home.path(Location::CheckoutLock { project }), Access::Exclusive).await }

async fn opened(store: &ClaimStore, _holding: &Lock, holder: &Holder) -> Result<Claim, StateFailure> {
    let (local, scope) = (literal!(Name, LOCAL), Scope::everything());
    match store.open(&local, scope.clone(), holder).await {
        Err(StateFailure::Held { .. }) => {
            store.environment(&local).take_over(&scope).await?;
            store.open(&local, scope, holder).await
        }
        opened => opened,
    }
}

pub(super) async fn entered(host: &Host, holding: &Lock, store: ClaimStore, guest: Option<zirbana::local::Docker>) -> Result<Claim, DeploymentError> {
    let root = host.root.clone();
    let disk = task::spawn_blocking(move || mounted_at(&root)).await.map_err(io::Error::from)??;
    let claim = opened(&store, holding, &host.claimant("run the local environment")).await?;
    let registering = claim.update(|state| {
        let (docker, earlier) = state.checkout.take().map_or_default(|held| (held.docker, held.guest));
        state.checkout = Some(Checkout { folder: host.root.clone().into_os_string(), disk, docker, guest: guest.or(earlier) });
        state.keep_key(&Snapshot::fresh_key());
        Ok::<_, DeploymentError>(())
    });
    registering.await?;
    Ok(claim)
}

pub(crate) async fn register(host: &Host, project: &Project) -> Result<(), DeploymentError> {
    let (home, project) = (EngineHome::User(&host.home), project.name.as_str());
    if registered(home, project).await?.is_some() {
        return Ok(());
    }
    let Some(holding) = vacant(home.path(Location::CheckoutLock { project })).await? else { return Ok(()) };
    let claim = entered(host, &holding, ClaimStore::checkout(home, project), None).await?;
    released(claim, Ok(())).await
}

pub(super) async fn reclaimed(home: EngineHome<'_>, project: &str, holder: &Holder) -> Result<Option<(Lock, Claim)>, DeploymentError> {
    let Some(_) = registered(home, project).await? else { return Ok(None) };
    let holding = locked(home, project).await?;
    let Some(_) = registered(home, project).await? else { return Ok(None) };
    let claim = opened(&ClaimStore::checkout(home, project), &holding, holder).await?;
    Ok(Some((holding, claim)))
}

pub(crate) async fn registered(home: EngineHome<'_>, project: &str) -> Result<Option<Checkout>, DeploymentError> {
    Ok(ClaimStore::checkout(home, project).read(&literal!(Name, LOCAL)).await?.checkout)
}

// --- [ENGINES]

pub(super) async fn records(home: EngineHome<'_>) -> Result<Vec<PathBuf>, DeploymentError> {
    let held = entries(home.path(Location::Directory(Directory::Checkouts))).await?;
    Ok(held.into_iter().filter(|(_, metadata)| metadata.is_dir()).map(|(records, _)| records).collect())
}

pub(super) async fn recorded(home: EngineHome<'_>) -> Result<Vec<(String, Checkout)>, DeploymentError> {
    let projects = records(home).await?.into_iter().filter_map(|records| records.file_name()?.to_str().filter(|name| !name.starts_with('.')).map(str::to_owned));
    let read = join_all(projects.map(async |project| (registered(home, &project).await, project))).await;
    let held = read.into_iter().filter_map(|(held, project)| {
        let held = held.inspect_err(|failure| tracing::warn!(project, error = %Report::new(failure), "the record of a checkout cannot be read"));
        Some((project, held.ok()??))
    });
    Ok(held.collect())
}

pub(super) async fn identified(docker: Docker) -> Result<(String, Docker), DockerError> { Ok((sessions::native(&docker).await?, docker)) }

pub(super) async fn engines(home: EngineHome<'_>, selected: Option<(String, Docker)>, checkouts: &[(String, Checkout)]) -> (BTreeMap<String, Docker>, Vec<DeploymentError>) {
    let held = checkouts.iter().filter_map(|(_, held)| held.docker.as_ref().map(|docker| docker.socket.clone()));
    let (sockets, unread) = remembered(home).await.unwrap_or_else(|failure| (Vec::new(), vec![failure]));
    let current = selected.as_ref().and_then(|(_, docker)| docker.host().local_socket());
    let elsewhere = held.chain(sockets).filter(|socket| Some(socket.as_path()) != current).collect::<BTreeSet<_>>();
    let reaching = elsewhere.iter().map(async |socket| {
        let reached = ready(Docker::connect(zirbana_docker::Host::socket(socket))).and_then(identified).await;
        reached.inspect_err(|failure| tracing::debug!(error = %Report::new(failure), socket = %socket.display(), "the engine of a checkout does not answer")).ok()
    });
    (join_all(reaching).await.into_iter().flatten().chain(selected).collect(), unread)
}

pub(crate) async fn rebind(host: &Host, folder: &Path, former: &str, bound: NonZero<usize>) -> Result<Rebound, DeploymentError> {
    let home = EngineHome::User(&host.home);
    let (id, docker) = identified(guest::connect(home).await?).await?;
    let current = CheckoutDocker::reached(&docker, Some(&id), folder)?;
    let checkouts = recorded(home).await?;
    let (mut engines, unread) = engines(home, Some((id, docker.clone())), &checkouts).await;
    DeploymentError::all(unread)?;
    let answering = engines.remove(former);
    let projects = checkouts.into_iter().filter(|(_, held)| held.folder == *folder).map(|(project, _)| project);
    let rebinding = projects.map(async |project| {
        let Some((_holding, claim)) = reclaimed(home, &project, &host.claimant("rebind")).await? else { return Ok(false) };
        let binding = async {
            let held = claim.state().checkout.as_ref().and_then(|held| held.docker.clone());
            let Some(held) = held.filter(|held| held.daemon == former) else { return Ok(false) };
            let records = home.path(Location::Checkout { project: &project });
            give_up(answering.clone(), held, &Project::new(NAMESPACE, &project), folder, records, bound).await?;
            let recording = claim.update(|state| {
                state.checkout = state.checkout.take().map(|checkout| checkout.using_engine(current.clone(), docker.host()));
                Ok::<_, DeploymentError>(())
            });
            recording.await.map(|()| true)
        };
        let outcome = binding.await;
        released(claim, outcome).await
    });
    let rebound = join_all(rebinding).await.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?;
    rebound.contains(&true).ok_or_else(|| CheckoutError::Unbound { root: folder.to_owned(), engine: former.to_owned() })?;
    Ok(Rebound { folder: folder.to_owned(), former: former.to_owned(), docker: current })
}

async fn give_up(answering: Option<Docker>, former: CheckoutDocker, project: &Project, root: &Path, records: PathBuf, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let answering = match answering {
        Some(engine) => Ok(Some(engine)),
        None => match ready(Docker::connect(zirbana_docker::Host::socket(&former.socket))).and_then(identified).await {
            Err(unread) if !unread.is_stopped() => Err(DeploymentError::from(unread).during(format!("learn whether Docker engine `{}` still answers at `{}`", former.daemon, former.socket.display()))),
            Ok((daemon, docker)) if daemon == former.daemon => Ok(Some(docker)),
            Ok(_) | Err(_) => Ok(None),
        },
    }?;
    match answering.as_ref() {
        None => Ok(()),
        Some(engine) => {
            let observed = engine.observe_project(project, bound).await?;
            let objects = observed.containers.iter().filter_map(name_of).chain(observed.volumes.iter().map(|volume| volume.name.as_str())).join(", ");
            let docker = CheckoutDocker::reached(engine, Some(&former.daemon), root).unwrap_or(former);
            objects.is_empty().ok_or_else(|| CheckoutError::Held { root: root.to_owned(), docker, objects })?;
            Ok(observed.volumes_complete.ok_or_else(|| CheckoutError::Volumes { root: root.to_owned(), records })?)
        }
    }
}

// --- [REMOVAL]

pub(super) async fn collect(
    engines: &BTreeMap<String, Docker>,
    home: EngineHome<'_>,
    bound: NonZero<usize>,
    stop: &CancellationToken,
) -> Result<(Vec<PathBuf>, Vec<DeploymentError>), DeploymentError> {
    let removing = stream::iter(records(home).await?).map(async |records| match records.file_name().and_then(OsStr::to_str) {
        Some(unfinished) if unfinished.starts_with('.') => fs_err::tokio::remove_dir_all(&records).await.map(|()| None).map_err(DeploymentError::from),
        Some(name) => remove(engines, home, &Project::new(NAMESPACE, name), &records, bound).await,
        None => Ok(None),
    });
    let (removed, failures): (Vec<_>, Vec<_>) = removing.buffer_unordered(bound.get()).take_until(stop.cancelled()).collect::<Vec<_>>().await.into_iter().partition_result();
    Ok((removed.into_iter().flatten().collect(), failures))
}

async fn remove(engines: &BTreeMap<String, Docker>, home: EngineHome<'_>, project: &Project, records: &Path, bound: NonZero<usize>) -> Result<Option<PathBuf>, DeploymentError> {
    let Some(holding) = vacant(home.path(Location::CheckoutLock { project: &project.name })).await? else { return Ok(None) };
    let Some(checkout) = registered(home, &project.name).await? else { return Ok(None) };
    let engine = checkout.docker.as_ref().and_then(|held| engines.get(&held.daemon));
    if !checkout.is_gone().await? {
        let discarding = engine.map(|docker| discard_unneeded(docker, project, &[], &[], true, bound));
        return OptionFuture::from(discarding).await.transpose().map(|_| None);
    }
    let root = PathBuf::from(&checkout.folder);
    let incomplete = |source: DeploymentError| source.during(format!("finish Docker cleanup for checkout `{}`. Rerun `zirbana prune`", root.display()));
    let observing = async {
        let Some(docker) = engine else { return checkout.require(None).map(|()| None).map_err(DeploymentError::from) };
        let observed = docker.observe_project(project, bound).await.map_err(|failures| incomplete(failures.into()))?;
        Ok::<_, DeploymentError>(Some((docker, observed)))
    };
    let observed = observing.await;
    if let Ok(Some((_, observed))) = &observed
        && observed.containers.iter().any(|held| labelled(labels(held), Label::Session).is_some())
    {
        return Ok(None);
    }
    services(home).reconcile(&service_prefix(project), &[], bound).await?;
    if let Some((docker, observed)) = observed? {
        let removing = async {
            docker.apply_plan(project, Plan::new(project, &[], &[], &observed)?, bound).await?;
            discard_unneeded(docker, project, &[], &[], true, bound).await
        };
        removing.await.map_err(incomplete)?;
        if !observed.volumes.is_empty() {
            let volumes = observed.volumes.iter().map(|volume| &volume.name).join(" ");
            tracing::warn!(folder = %root.display(), volumes, "the checkout is gone and its volumes remain until `docker volume rm` removes them");
        }
        observed.volumes_complete.ok_or_else(|| CheckoutError::Volumes { root: root.clone(), records: records.to_owned() })?;
        if !observed.volumes.is_empty() {
            return Ok(None);
        }
    }
    let records = Placement { path: records.to_owned(), content: Content::Absent };
    let forgetting = task::spawn_blocking(move || {
        let _holding = holding;
        place([records])
    });
    forgetting.await.map_err(io::Error::from)??;
    Ok(Some(root))
}
