use core::num::NonZero;
use std::error::Report;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::task;
use tokio_util::sync::CancellationToken;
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
use crate::state::{Claim, ClaimStore};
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
    pub socket: String,
}

#[derive(Debug, thiserror::Error)]
pub enum CheckoutError {
    #[error("checkout `{}` uses Docker daemon `{expected}`, last reached at `{socket}`. Select its socket with DOCKER_HOST. The selected daemon is {observed}", .root.display())]
    Daemon { root: PathBuf, expected: String, socket: String, observed: String },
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
            Err(CheckoutError::Daemon { root: PathBuf::from(&self.folder), expected: daemon.clone(), socket: socket.clone(), observed: id.unwrap_or("unavailable or unidentified").to_owned() })
        })
    }

    pub(crate) fn bound(self, docker: &Docker, id: Option<&str>) -> Result<Self, CheckoutError> {
        self.require(id)?;
        let socket = match docker.host() {
            Endpoint::Socket(path) | Endpoint::VirtualMachine(path) => format!("unix://{}", path.display()),
            _ => "an unidentified socket".to_owned(),
        };
        let daemon = id.filter(|text| !text.is_empty()).ok_or_else(|| CheckoutError::Identity { root: PathBuf::from(&self.folder) })?.to_owned();
        Ok(Self { docker: Some(CheckoutDocker { daemon, socket }), ..self })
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
    let held = claim.state().checkout.clone();
    let checkout = Checkout { folder: host.root.clone().into_os_string(), disk, docker: held.as_ref().and_then(|held| held.docker.clone()) };
    if held.as_ref() != Some(&checkout) {
        let registering = claim.update(|state| {
            state.checkout = Some(checkout);
            Ok::<_, DeploymentError>(())
        });
        registering.await?;
    }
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

pub(super) async fn collect(docker: Option<&Docker>, folder: &Path, bound: NonZero<usize>, stop: &CancellationToken) -> Result<(Vec<PathBuf>, Vec<DeploymentError>), DeploymentError> {
    let recorded = entries(EngineHome::User(folder).path(Location::Directory(Directory::Checkouts))).await?;
    let recorded = recorded.into_iter().filter(|(_, metadata)| metadata.is_dir()).map(|(records, _)| records);
    let reached = OptionFuture::from(docker.cloned().map(identified)).await.transpose()?;
    let removing = stream::iter(recorded).map(async |records| match records.file_name().and_then(OsStr::to_str) {
        Some(unfinished) if unfinished.starts_with('.') => fs_err::tokio::remove_dir_all(&records).await.map(|()| None).map_err(DeploymentError::from),
        Some(name) => remove(reached.as_ref(), folder, &Project::new(NAMESPACE, name), &records, bound).await,
        None => Ok(None),
    });
    let (removed, failures): (Vec<_>, Vec<_>) = removing.buffer_unordered(bound.get()).take_until(stop.cancelled()).collect::<Vec<_>>().await.into_iter().partition_result();
    Ok((removed.into_iter().flatten().collect(), failures))
}

pub(super) async fn discard_images(docker: &Docker, project: &Project, _holding: &Lock, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
    docker.prune_images(Some(&built(project)), |_, image| built_app(project, image).is_none(), bound).await.map(drop)
}

async fn identified(docker: Docker) -> Result<(Docker, Option<String>), DockerError> {
    let native = docker.api().info().await?;
    Ok((docker, native.id))
}

async fn remove(reached: Option<&(Docker, Option<String>)>, folder: &Path, project: &Project, records: &Path, bound: NonZero<usize>) -> Result<Option<PathBuf>, DeploymentError> {
    let Some(holding) = vacant(lock(folder, &project.name)).await? else { return Ok(None) };
    let Some(checkout) = registered(folder, &project.name).await? else { return Ok(None) };
    let elsewhere = checkout.docker.as_ref().filter(|held| reached.and_then(|(_, daemon)| daemon.as_deref()) != Some(held.daemon.as_str())).and_then(|held| held.socket.strip_prefix("unix://"));
    let recorded = OptionFuture::from(elsewhere.map(async |socket| identified(Endpoint::socket(Path::new(socket)).answer().await?).await)).await.transpose();
    let recorded = recorded.unwrap_or_else(|failure| {
        tracing::debug!(error = %Report::new(failure), folder = %Path::new(&checkout.folder).display(), "the recorded engine of a checkout does not answer");
        None
    });
    let reached = recorded.as_ref().or(reached);
    let required = checkout.require(reached.and_then(|(_, daemon)| daemon.as_deref()));
    let reached = reached.filter(|_| checkout.docker.is_some());
    if !checkout.is_gone().await? {
        let discarding = reached.filter(|_| required.is_ok()).map(|(docker, _)| discard_images(docker, project, &holding, bound));
        return Ok(OptionFuture::from(discarding).await.transpose().map(|_| None)?);
    }
    let root = PathBuf::from(&checkout.folder);
    let incomplete =
        |source: DeploymentError| source.during(format!("finish Docker cleanup for checkout `{}`. Rerun `zirbana prune` with the original Docker socket selected by DOCKER_HOST", root.display()));
    let observing = async {
        required?;
        let Some((docker, _)) = reached else { return Ok(None) };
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
