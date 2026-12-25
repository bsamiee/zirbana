use core::future::ready;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryFutureExt, stream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use tokio::task;
use tokio_util::sync::CancellationToken;
use zirbana::app::process::Ready;
use zirbana::literal;
use zirbana::reference::LOCAL;
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{Docker, DockerError, Host as Endpoint, Label, Project};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_filesystem::replacement::{Content, Placement, place};
use zirbana_machine::Machine;
use zirbana_state::{Holder, Scope, StateFailure};

use super::cleanup::{entries, vacant};
use super::guest;
use crate::application::image::discard_unneeded;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, released};
use crate::machines::daemons::{manager, service_prefix};
use crate::ownership::{NAMESPACE, labelled};
use crate::state::{Claim, ClaimStore, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Checkout {
    pub folder: OsString,
    pub disk: Option<OsString>,
    pub docker: Option<CheckoutDocker>,
    pub guest: Option<zirbana::local::Docker>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutDocker {
    pub daemon: String,
    pub socket: PathBuf,
}

#[derive(Debug, Serialize, derive_more::Display)]
#[display("checkout {} uses Docker engine {} at {} in place of {former}\n", folder.display(), docker.daemon, docker.socket.display())]
pub struct Rebound {
    pub folder: PathBuf,
    pub former: String,
    pub docker: CheckoutDocker,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CheckoutError {
    #[error("checkout `{0}` uses Docker engine `{expected}`, last reached at `{1}`. Found instead: {observed}. Start the engine, or select its socket with DOCKER_HOST. If it was reset or removed, `zirbana rebind {expected} --folder '{0}'` gives up its data", .root.display(), .socket.display())]
    Daemon { root: PathBuf, expected: String, socket: PathBuf, observed: String },
    #[error("Docker engine `{}` answers at `{}` and still holds {objects} of checkout `{}`. Select that socket with DOCKER_HOST to keep the data, or remove these objects there first", .docker.daemon, .docker.socket.display(), .root.display())]
    Held { root: PathBuf, docker: CheckoutDocker, objects: String },
    #[error("no readable record binds checkout `{}` to Docker engine `{engine}`", .root.display())]
    Unbound { root: PathBuf, engine: String },
    #[error("the Docker engine for checkout `{}` did not report its native ID. Select a socket reporting an ID before changing Docker workloads", .root.display())]
    Identity { root: PathBuf },
    #[error("incomplete Docker volume list for `{}`. Records remain at `{}`. Repeat the command once its engine lists them all", .root.display(), .records.display())]
    Volumes { root: PathBuf, records: PathBuf },
}

impl CheckoutError {
    pub(crate) const fn class(&self) -> FailureClass { if matches!(self, Self::Volumes { .. }) { FailureClass::Unavailable } else { FailureClass::Refused } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OWNERSHIP]

impl CheckoutDocker {
    fn reached(docker: &Docker, id: Option<&str>) -> Option<Self> {
        match (docker.host(), id.filter(|text| !text.is_empty())) {
            (Endpoint::Socket(socket) | Endpoint::VirtualMachine(socket), Some(daemon)) => Some(Self { daemon: daemon.to_owned(), socket: socket.to_path_buf() }),
            _ => None,
        }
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
        let docker = CheckoutDocker::reached(docker, id).ok_or_else(|| CheckoutError::Identity { root: PathBuf::from(&self.folder) })?;
        Ok(Self { docker: Some(docker), ..self })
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

fn lock(home: &Path, project: &str) -> PathBuf { EngineHome::User(home).path(Location::CheckoutLock { project }) }

pub(crate) async fn locked(home: &Path, project: &str) -> io::Result<Lock> { Lock::acquire_async(lock(home, project), Access::Exclusive).await }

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

pub(crate) async fn claimed(host: &Host, project: &Project, store: ClaimStore, guest: Option<zirbana::local::Docker>) -> Result<(Lock, Claim), DeploymentError> {
    let holding = locked(&host.home, &project.name).await?;
    let claim = entered(host, &holding, store, guest).await?;
    Ok((holding, claim))
}

async fn entered(host: &Host, holding: &Lock, store: ClaimStore, guest: Option<zirbana::local::Docker>) -> Result<Claim, DeploymentError> {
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
    if registered(&host.home, &project.name).await?.is_some() {
        return Ok(());
    }
    let Some(holding) = vacant(lock(&host.home, &project.name)).await? else { return Ok(()) };
    let claim = entered(host, &holding, ClaimStore::checkout(&host.home, &project.name), None).await?;
    released(claim, Ok(())).await
}

pub(super) async fn reclaimed(home: &Path, project: &str, holder: &Holder) -> Result<Option<(Lock, Claim)>, DeploymentError> {
    let is_registered = async || Ok::<_, DeploymentError>(registered(home, project).await?.is_some());
    if !is_registered().await? {
        return Ok(None);
    }
    let holding = locked(home, project).await?;
    if !is_registered().await? {
        return Ok(None);
    }
    let claim = opened(&ClaimStore::checkout(home, project), &holding, holder).await?;
    Ok(Some((holding, claim)))
}

pub(crate) async fn registered(home: &Path, project: &str) -> Result<Option<Checkout>, DeploymentError> { Ok(ClaimStore::checkout(home, project).read(&literal!(Name, LOCAL)).await?.checkout) }

// --- [ENGINES]

async fn records(folder: &Path) -> Result<Vec<PathBuf>, DeploymentError> {
    let held = entries(EngineHome::User(folder).path(Location::Directory(Directory::Checkouts))).await?;
    Ok(held.into_iter().filter(|(_, metadata)| metadata.is_dir()).map(|(records, _)| records).collect())
}

pub(super) async fn recorded(folder: &Path) -> Result<Vec<(String, Checkout)>, DeploymentError> {
    let projects = records(folder).await?.into_iter().filter_map(|records| records.file_name()?.to_str().filter(|name| !name.starts_with('.')).map(str::to_owned));
    let read = join_all(projects.map(async |project| (registered(folder, &project).await, project))).await;
    let held = read.into_iter().filter_map(|(held, project)| {
        let held = held.inspect_err(|failure| tracing::warn!(project, error = %Report::new(failure), "the record of a checkout cannot be read"));
        Some((project, held.ok()??))
    });
    Ok(held.collect())
}

async fn identified(docker: Docker) -> Result<(String, Docker), DockerError> {
    let native = docker.clone().with_request_timeout(Ready::within().into()).api().info().await?;
    Ok((native.id.unwrap_or_default(), docker))
}

pub(super) async fn engines(folder: &Path, selected: Option<Docker>) -> Result<BTreeMap<String, Docker>, DeploymentError> {
    let selected = OptionFuture::from(selected.map(identified)).await.transpose()?;
    let held = recorded(folder).await?.into_iter().filter_map(|(_, held)| held.docker);
    let elsewhere = held.filter(|held| selected.as_ref().is_none_or(|(daemon, _)| *daemon != held.daemon)).map(|held| held.socket).collect::<BTreeSet<_>>();
    let reaching = elsewhere.iter().map(async |socket| {
        let reached = ready(Docker::connect(Endpoint::socket(socket))).and_then(identified).await;
        reached.inspect_err(|failure| tracing::debug!(error = %Report::new(failure), socket = %socket.display(), "the engine of a checkout does not answer")).ok()
    });
    Ok(join_all(reaching).await.into_iter().flatten().chain(selected).collect())
}

pub(crate) async fn rebind(host: &Host, folder: &Path, former: &str, bound: NonZero<usize>) -> Result<Rebound, DeploymentError> {
    let home = host.home.as_path();
    let (id, docker) = identified(guest::connect(EngineHome::User(home)).await?).await?;
    let current = CheckoutDocker::reached(&docker, Some(&id)).ok_or_else(|| CheckoutError::Identity { root: folder.to_owned() })?;
    let answering = engines(home, None).await?.remove(former).or_else(|| (id == former).then_some(docker));
    let projects = recorded(home).await?.into_iter().filter(|(_, held)| held.folder == *folder).map(|(project, _)| project);
    let rebinding = projects.map(async |project| {
        let Some((_holding, claim)) = reclaimed(home, &project, &host.claimant("rebind")).await? else { return Ok(None) };
        let binding = async {
            let checkout = claim.state().checkout.clone();
            let Some(former) = checkout.and_then(|held| held.docker).filter(|held| held.daemon == former) else { return Ok(None) };
            let records = EngineHome::User(home).path(Location::Checkout { project: &project });
            given_up(answering.as_ref(), former, &Project::new(NAMESPACE, &project), (folder, records), bound).await?;
            let recording = claim.update(|state| {
                state.checkout.iter_mut().for_each(|held| held.docker = Some(current.clone()));
                Ok::<_, DeploymentError>(())
            });
            recording.await.map(Some)
        };
        let outcome = binding.await;
        released(claim, outcome).await
    });
    let rebound = join_all(rebinding).await.into_iter().collect::<Result<Vec<Option<()>>, DeploymentError>>()?;
    rebound.contains(&Some(())).ok_or_else(|| CheckoutError::Unbound { root: folder.to_owned(), engine: former.to_owned() })?;
    Ok(Rebound { folder: folder.to_owned(), former: former.to_owned(), docker: current })
}

async fn given_up(answering: Option<&Docker>, former: CheckoutDocker, project: &Project, (root, records): (&Path, PathBuf), bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let Some(engine) = answering else {
        let asked = ready(Docker::connect(Endpoint::socket(&former.socket))).and_then(identified).await;
        let unread = asked.err().filter(|failure| !failure.is_stopped());
        let asking = || format!("learn whether Docker engine `{}` still answers at `{}`", former.daemon, former.socket.display());
        return unread.map_or(Ok(()), |failure| Err(DeploymentError::from(failure).during(asking())));
    };
    let observed = engine.observe_project(project, bound).await?;
    let objects = observed.containers.iter().filter_map(name_of).chain(observed.volumes.iter().map(|volume| volume.name.as_str())).join(", ");
    let docker = CheckoutDocker::reached(engine, Some(&former.daemon)).unwrap_or(former);
    objects.is_empty().ok_or_else(|| CheckoutError::Held { root: root.to_owned(), docker, objects })?;
    Ok(observed.volumes_complete.ok_or_else(|| CheckoutError::Volumes { root: root.to_owned(), records })?)
}

// --- [REMOVAL]

pub(super) async fn collect(engines: &BTreeMap<String, Docker>, folder: &Path, bound: NonZero<usize>, stop: &CancellationToken) -> Result<(Vec<PathBuf>, Vec<DeploymentError>), DeploymentError> {
    let removing = stream::iter(records(folder).await?).map(async |records| match records.file_name().and_then(OsStr::to_str) {
        Some(unfinished) if unfinished.starts_with('.') => fs_err::tokio::remove_dir_all(&records).await.map(|()| None).map_err(DeploymentError::from),
        Some(name) => remove(engines, folder, &Project::new(NAMESPACE, name), &records, bound).await,
        None => Ok(None),
    });
    let (removed, failures): (Vec<_>, Vec<_>) = removing.buffer_unordered(bound.get()).take_until(stop.cancelled()).collect::<Vec<_>>().await.into_iter().partition_result();
    Ok((removed.into_iter().flatten().collect(), failures))
}

async fn remove(engines: &BTreeMap<String, Docker>, folder: &Path, project: &Project, records: &Path, bound: NonZero<usize>) -> Result<Option<PathBuf>, DeploymentError> {
    let Some(holding) = vacant(lock(folder, &project.name)).await? else { return Ok(None) };
    let Some(checkout) = registered(folder, &project.name).await? else { return Ok(None) };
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
    manager(Machine::Local, folder).reconcile(&service_prefix(project), &[], bound).await?;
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
