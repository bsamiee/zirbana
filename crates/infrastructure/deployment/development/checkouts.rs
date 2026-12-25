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
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::task;
use tokio_util::sync::CancellationToken;
use zirbana::app::process::Ready;
use zirbana::literal;
use zirbana::reference::LOCAL;
use zirbana_docker::containers::labels;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{Docker, DockerError, Host as Endpoint, Label, Project};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_filesystem::replacement::{Content, Placement, place};
use zirbana_machine::Machine;
use zirbana_state::{Holder, Scope, StateFailure};

use super::cleanup::{entries, vacant};
use crate::application::image::{built, built_app};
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
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutDocker {
    pub daemon: String,
    pub socket: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum CheckoutError {
    #[error("checkout `{}` uses Docker daemon `{expected}`, last reached at `{}`. Start it, or select its socket with DOCKER_HOST. Found instead: {observed}", .root.display(), .socket.display())]
    Daemon { root: PathBuf, expected: String, socket: PathBuf, observed: String },
    #[error("the Docker daemon for checkout `{}` did not report its native ID. Select a socket reporting an ID before changing Docker workloads", .root.display())]
    Identity { root: PathBuf },
    #[error("incomplete Docker volume list for `{}`. Records remain at `{}`. Restore the original daemon and rerun `zirbana prune`", .root.display(), .records.display())]
    Volumes { root: PathBuf, records: PathBuf },
}

impl CheckoutError {
    pub(crate) const fn class(&self) -> FailureClass { if matches!(self, Self::Volumes { .. }) { FailureClass::Unavailable } else { FailureClass::Refused } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OWNERSHIP]

impl Checkout {
    pub(crate) fn require(&self, id: Option<&str>) -> Result<(), CheckoutError> {
        let id = id.filter(|text| !text.is_empty());
        let foreign = self.docker.as_ref().filter(|held| id != Some(held.daemon.as_str()));
        foreign.map_or(Ok(()), |CheckoutDocker { daemon, socket }| {
            Err(CheckoutError::Daemon { root: PathBuf::from(&self.folder), expected: daemon.clone(), socket: socket.clone(), observed: id.unwrap_or("no daemon that states its ID").to_owned() })
        })
    }

    pub(crate) fn bound(self, docker: &Docker, id: Option<&str>) -> Result<Self, CheckoutError> {
        self.require(id)?;
        match (docker.host(), id.filter(|text| !text.is_empty())) {
            (Endpoint::Socket(socket) | Endpoint::VirtualMachine(socket), Some(daemon)) =>
                Ok(Self { docker: Some(CheckoutDocker { daemon: daemon.to_owned(), socket: socket.to_path_buf() }), ..self }),
            _ => Err(CheckoutError::Identity { root: self.folder.into() }),
        }
    }

    async fn is_gone(&self) -> io::Result<bool> {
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

pub(crate) async fn claimed(host: &Host, project: &Project, store: ClaimStore) -> Result<(Lock, Claim), DeploymentError> {
    let holding = locked(&host.home, &project.name).await?;
    let claim = entered(host, &holding, store).await?;
    Ok((holding, claim))
}

async fn entered(host: &Host, holding: &Lock, store: ClaimStore) -> Result<Claim, DeploymentError> {
    let root = host.root.clone();
    let disk = task::spawn_blocking(move || mounted_at(&root)).await.map_err(io::Error::from)??;
    let claim = opened(&store, holding, &host.claimant("run the local environment")).await?;
    let registering = claim.update(|state| {
        let docker = state.checkout.take().and_then(|held| held.docker);
        state.checkout = Some(Checkout { folder: host.root.clone().into_os_string(), disk, docker });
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
    let claim = entered(host, &holding, ClaimStore::checkout(&host.home, &project.name)).await?;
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

// --- [REMOVAL]

async fn records(folder: &Path) -> Result<Vec<PathBuf>, DeploymentError> {
    let held = entries(EngineHome::User(folder).path(Location::Directory(Directory::Checkouts))).await?;
    Ok(held.into_iter().filter(|(_, metadata)| metadata.is_dir()).map(|(records, _)| records).collect())
}

async fn identified(docker: Docker) -> Result<(String, Docker), DockerError> {
    let native = docker.clone().with_request_timeout(Ready::within().into()).api().info().await?;
    Ok((native.id.unwrap_or_default(), docker))
}

pub(super) async fn engines(folder: &Path, selected: Option<Docker>) -> Result<BTreeMap<String, Docker>, DeploymentError> {
    let selected = OptionFuture::from(selected.map(identified)).await.transpose()?;
    let names = records(folder).await?.into_iter().filter_map(|records| records.file_name()?.to_str().filter(|name| !name.starts_with('.')).map(str::to_owned));
    let held = join_all(names.map(async |name| registered(folder, &name).await)).await.into_iter().filter_map(|read| read.ok()??.docker);
    let elsewhere = held.filter(|held| selected.as_ref().is_none_or(|(daemon, _)| *daemon != held.daemon)).map(|held| held.socket).collect::<BTreeSet<_>>();
    let reaching = elsewhere.iter().map(async |socket| {
        let reached = ready(Docker::connect(Endpoint::socket(socket))).and_then(identified).await;
        reached.inspect_err(|failure| tracing::debug!(error = %Report::new(failure), socket = %socket.display(), "the engine of a checkout does not answer")).ok()
    });
    Ok(join_all(reaching).await.into_iter().flatten().chain(selected).collect())
}

pub(super) async fn collect(engines: &BTreeMap<String, Docker>, folder: &Path, bound: NonZero<usize>, stop: &CancellationToken) -> Result<(Vec<PathBuf>, Vec<DeploymentError>), DeploymentError> {
    let removing = stream::iter(records(folder).await?).map(async |records| match records.file_name().and_then(OsStr::to_str) {
        Some(unfinished) if unfinished.starts_with('.') => fs_err::tokio::remove_dir_all(&records).await.map(|()| None).map_err(DeploymentError::from),
        Some(name) => remove(engines, folder, &Project::new(NAMESPACE, name), &records, bound).await,
        None => Ok(None),
    });
    let (removed, failures): (Vec<_>, Vec<_>) = removing.buffer_unordered(bound.get()).take_until(stop.cancelled()).collect::<Vec<_>>().await.into_iter().partition_result();
    Ok((removed.into_iter().flatten().collect(), failures))
}

pub(super) async fn discard_images(docker: &Docker, project: &Project, _holding: &Lock, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
    docker.prune_images(Some(&built(project)), |_, image| built_app(project, image).is_none(), bound).await.map(drop)
}

async fn remove(engines: &BTreeMap<String, Docker>, folder: &Path, project: &Project, records: &Path, bound: NonZero<usize>) -> Result<Option<PathBuf>, DeploymentError> {
    let Some(holding) = vacant(lock(folder, &project.name)).await? else { return Ok(None) };
    let Some(checkout) = registered(folder, &project.name).await? else { return Ok(None) };
    let engine = checkout.docker.as_ref().and_then(|held| engines.get(&held.daemon));
    if !checkout.is_gone().await? {
        let discarding = engine.map(|docker| discard_images(docker, project, &holding, bound));
        return Ok(OptionFuture::from(discarding).await.transpose().map(|_| None)?);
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
            discard_images(docker, project, &holding, bound).await?;
            Ok::<_, DeploymentError>(())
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
