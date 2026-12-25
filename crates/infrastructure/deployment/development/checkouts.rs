use core::num::NonZero;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use tokio::task;
use zirbana::literal;
use zirbana::reference::LOCAL;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{Docker, Host as Endpoint, Project};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_machine::Machine;
use zirbana_state::{Holder, Scope};

use super::cleanup::entries;
use crate::application::image::is_built_for;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, released};
use crate::machines::daemons::{manager, service_prefix};
use crate::ownership::NAMESPACE;
use crate::state::{Claim, ClaimStore};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Checkout {
    pub folder: OsString,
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
}

pub(crate) async fn locked(home: &Path, project: &str) -> io::Result<Lock> { Lock::acquire_async(EngineHome::User(home).path(Location::CheckoutLock { project }), Access::Exclusive).await }

pub(crate) async fn claimed(host: &Host, project: &Project, store: ClaimStore) -> Result<(Lock, Claim), DeploymentError> {
    let holding = locked(&host.home, &project.name).await?;
    let claim = store.open(&literal!(Name, LOCAL), Scope::everything(), &host.claimant("run the local environment")).await?;
    if claim.state().contents.checkout.is_none() {
        let checkout = Checkout { folder: host.root.clone().into_os_string(), docker: None };
        let registering = claim.update(|state| {
            state.contents.checkout = Some(checkout);
            Ok::<_, DeploymentError>(())
        });
        registering.await?;
    }
    Ok((holding, claim))
}

pub(crate) async fn register(host: &Host, project: &Project) -> Result<(), DeploymentError> {
    let (_holding, claim) = claimed(host, project, ClaimStore::checkout(&host.home, &project.name)).await?;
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
    Ok(Some((holding, ClaimStore::checkout(home, project).open(&literal!(Name, LOCAL), Scope::everything(), holder).await?)))
}

pub(crate) async fn registered(home: &Path, project: &str) -> Result<Option<Checkout>, DeploymentError> {
    Ok(ClaimStore::checkout(home, project).read(&literal!(Name, LOCAL)).await?.contents.checkout)
}

async fn is_abandoned(folder: &Path, backend: &str) -> Result<bool, DeploymentError> {
    let listed = entries(EngineHome::User(folder).path(Location::Directory(Directory::Checkouts))).await?;
    let projects = listed.iter().filter_map(|(path, _)| path.file_name()?.to_str()).filter(|project| project.split_once('.').is_some_and(|(held, _)| held == backend));
    for project in projects {
        if let Some(checkout) = registered(folder, project).await?
            && fs_err::tokio::try_exists(&checkout.folder).await?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

// --- [REMOVAL]

pub(super) async fn collect(docker: Option<&Docker>, folder: &Path, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    let recorded = entries(EngineHome::User(folder).path(Location::Directory(Directory::Checkouts))).await?;
    for (records, name) in recorded.iter().filter(|(_, metadata)| metadata.is_dir()).filter_map(|(path, _)| Some((path, path.file_name()?.to_str()?))) {
        failures.extend(remove(docker, folder, &Project::new(NAMESPACE, name), records, bound).await.err());
    }
    DeploymentError::all(failures)
}

async fn remove(docker: Option<&Docker>, folder: &Path, project: &Project, records: &Path, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let path = EngineHome::User(folder).path(Location::CheckoutLock { project: &project.name });
    let Some(holding) = task::spawn_blocking(move || Lock::try_acquire(&path, Access::Exclusive)).await.map_err(io::Error::from)?? else { return Ok(()) };
    let Some(checkout) = registered(folder, &project.name).await? else { return Ok(()) };
    let root = PathBuf::from(&checkout.folder);
    if fs_err::tokio::try_exists(&root).await? {
        return Ok(());
    }
    manager(Machine::Local, folder).reconcile(&service_prefix(project), &[], bound).await?;
    if checkout.docker.is_some() {
        let Some(docker) = docker else { return Ok(checkout.require(None)?) };
        let incomplete =
            |source: DeploymentError| source.during(format!("finish Docker cleanup for checkout `{}`. Rerun `zirbana prune` with the original Docker socket selected by DOCKER_HOST", root.display()));
        let native = docker.api().info().await.map_err(|source| incomplete(source.into()))?;
        checkout.require(native.id.as_deref())?;
        let removing = async {
            let observed = docker.observe_project(project, bound).await?;
            docker.apply_plan(project, Plan::new(project, &[], &[], &observed)?, bound).await?;
            if let Some((backend, _)) = project.name.split_once('.')
                && is_abandoned(folder, backend).await?
            {
                docker.prune_images(|held| !is_built_for(backend, held), bound).await?;
            }
            Ok::<_, DeploymentError>(observed)
        };
        let observed = removing.await.map_err(incomplete)?;
        if !observed.volumes.is_empty() {
            let volumes = observed.volumes.iter().map(|volume| &volume.name).join(" ");
            tracing::warn!(folder = %root.display(), volumes, "the checkout is gone and its volumes remain until `docker volume rm` removes them");
        }
        observed.volumes_complete.ok_or_else(|| CheckoutError::Volumes { root, records: records.to_owned() })?;
        if !observed.volumes.is_empty() {
            return Ok(());
        }
    }
    let records = records.to_owned();
    Ok(task::spawn_blocking(move || {
        let _holding = holding;
        fs_err::remove_dir_all(records)
    })
    .await
    .map_err(io::Error::from)??)
}
