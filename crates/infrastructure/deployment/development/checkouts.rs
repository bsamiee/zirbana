use core::num::NonZero;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use tokio::task;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{Docker, DockerError, Host, Project};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_machine::Machine;

use super::cleanup::entries;
use crate::DeploymentError;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::machines::daemons::{manager, reconcile, service_prefix};
use crate::ownership::NAMESPACE;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckoutDocker {
    daemon: String,
    socket: String,
}

#[derive(Debug, thiserror::Error)]
pub enum CheckoutError {
    #[error("could not read or write checkout ownership at `{}`. Keep the checkout records until its Docker daemon is identified", .path.display())]
    Record { path: PathBuf, source: io::Error },
    #[error("checkout `{}` uses Docker daemon `{expected}`, last reached at `{socket}`. Select its socket with DOCKER_HOST. The selected daemon is {observed}", .root.display())]
    Daemon { root: PathBuf, expected: String, socket: String, observed: String },
    #[error("the Docker daemon for checkout `{}` did not report its native ID. Select a socket reporting an ID before changing Docker workloads", .root.display())]
    Identity { root: PathBuf },
    #[error("could not finish Docker cleanup for checkout `{}`. Rerun `zirbana prune` with the original Docker socket selected by DOCKER_HOST", .root.display())]
    Cleanup { root: PathBuf, source: Box<DeploymentError> },
    #[error("incomplete Docker volume list for `{}`. Records remain at `{}`. Restore the original daemon and rerun `zirbana prune`", .root.display(), .records.display())]
    Volumes { root: PathBuf, records: PathBuf },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OWNERSHIP]

impl CheckoutDocker {
    fn file(records: &Path) -> PathBuf { records.join(".docker.json") }

    pub(crate) async fn read(records: &Path) -> Result<Option<Self>, CheckoutError> {
        let path = Self::file(records);
        match fs_err::tokio::read(&path).await {
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(None),
            read => read
                .and_then(|bytes| zirbana::decoding::read(&bytes).map_err(|source| io::Error::new(ErrorKind::InvalidData, source)))
                .map(Some)
                .map_err(|source| CheckoutError::Record { path, source }),
        }
    }

    pub(crate) fn require(&self, root: &Path, id: Option<&str>) -> Result<(), CheckoutError> {
        let id = id.filter(|text| !text.is_empty());
        (id == Some(self.daemon.as_str())).ok_or_else(|| CheckoutError::Daemon {
            root: root.to_owned(),
            expected: self.daemon.clone(),
            socket: self.socket.clone(),
            observed: id.unwrap_or("unavailable or unidentified").to_owned(),
        })
    }

    pub(crate) fn bind(held: &mut Option<Self>, (records, root): (&Path, &Path), (docker, id): (&Docker, Option<&str>)) -> Result<(), CheckoutError> {
        let socket = match docker.host() {
            Host::Socket(path) | Host::VirtualMachine(path) => format!("unix://{}", path.display()),
            _ => "an unidentified socket".to_owned(),
        };
        if held.as_ref().is_some_and(|held| held.socket == socket) {
            return Ok(());
        }
        let daemon = id.filter(|text| !text.is_empty()).ok_or_else(|| CheckoutError::Identity { root: root.to_owned() })?.to_owned();
        let (path, bound) = (Self::file(records), Self { daemon, socket });
        let written = serde_json::to_vec(&bound).map_err(io::Error::from).and_then(|bytes| zirbana_filesystem::replace(&path, 0o600, bytes.as_slice()));
        written.map_err(|source| CheckoutError::Record { path, source })?;
        *held = Some(bound);
        Ok(())
    }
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
    let home = EngineHome::User(folder);
    let path = home.path(Location::CheckoutLock { project: &project.name });
    let Some(holding) = task::spawn_blocking(move || Lock::try_acquire(&path, Access::Exclusive)).await.map_err(io::Error::from)?? else { return Ok(()) };
    let root = match fs_err::tokio::read(home.path(Location::CheckoutFolder { project: &project.name })).await {
        Err(absent) if absent.kind() == ErrorKind::NotFound => return Ok(()),
        read => PathBuf::from(OsString::from_vec(read?)),
    };
    if fs_err::tokio::try_exists(&root).await? {
        return Ok(());
    }
    reconcile(&manager(Machine::Local, folder), &service_prefix(project), &[], bound).await?;
    if let Some(owner) = CheckoutDocker::read(records).await? {
        let Some(docker) = docker else { return Ok(owner.require(&root, None)?) };
        let incomplete = |source| CheckoutError::Cleanup { root: root.clone(), source: Box::new(source) };
        let native = docker.api().info().await.map_err(|source| incomplete(DockerError::from(source).into()))?;
        owner.require(&root, native.id.as_deref())?;
        let removing = async {
            let observed = docker.observe_project(project, bound).await?;
            docker.apply_plan(project, Plan::new(project, &[], &[], &observed)?, Vec::new(), &BTreeSet::new(), bound).await?;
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
