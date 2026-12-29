use std::path::PathBuf;

use bollard::models::Volume;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind};
use zirbana_backup::Subject;
use zirbana_docker::{Docker, Project};
use zirbana_object_storage::{BucketArchive, BucketError, BucketRestore};
use zirbana_placement::{
    catalog::ServiceEngine,
    services::{Instance, ServicePlacement, ShareKind},
};

use super::Archives;
use crate::{
    DeploymentError,
    host::Run,
    record::{Retained, created},
    services::{ServiceTarget, object_storage},
    state::Snapshot,
    volumes::directories::Directory,
};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod rehearsal;
mod restoration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Data {
    Volume(Address),
    Bucket { owner: Address, instance: Name, name: String, writable: bool },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Contents {
    Volume,
    Bucket(BucketArchive),
}

pub(super) enum Source<'opened> {
    Volume { docker: &'opened Docker, project: &'opened Project, observed: Box<Volume>, identity: Retained },
    Bucket { target: ServiceTarget<'opened>, name: &'opened str, owner: &'opened Address },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn buckets<'placed, P: ServicePlacement + 'placed>(instances: impl IntoIterator<Item = &'placed Instance<P>>) -> impl Iterator<Item = Data> {
    instances.into_iter().filter(|instance| matches!(instance.placed.engine(), Some(ServiceEngine::Seaweedfs | ServiceEngine::Rustfs))).flat_map(|instance| {
        instance.shares.iter().filter(|share| matches!(share.kind, ShareKind::Bucket(_))).map(|share| Data::Bucket {
            owner: share.owner.clone(),
            instance: instance.name().clone(),
            name: share.object().to_owned(),
            writable: !share.is_read(),
        })
    })
}

pub(crate) fn subjects<P: ServicePlacement>(instances: &[Instance<P>], volumes: impl IntoIterator<Item = Address>) -> impl Iterator<Item = Data> {
    let managed = instances.iter().filter_map(|instance| Some(Address::from(instance.volume.as_ref()?))).collect::<std::collections::BTreeSet<_>>();
    buckets(instances).chain(volumes.into_iter().filter(move |owner| !managed.contains(owner)).map(Data::Volume))
}

impl Data {
    pub(crate) const fn owner(&self) -> &Address {
        match self {
            Self::Volume(owner) | Self::Bucket { owner, .. } => owner,
        }
    }

    pub(crate) fn subject(&self) -> Subject { subject(self.owner()) }

    pub(crate) fn covered(&self, state: &Snapshot) -> bool { covered(state, self.owner()) }

    pub(super) fn server(&self, state: &Snapshot) -> Option<Address> {
        match self {
            Self::Volume(_) => None,
            Self::Bucket { instance, .. } => Some(state.services.address(instance)),
        }
    }

    pub(super) fn machine<'state>(&self, state: &'state Snapshot) -> Option<&'state Name> {
        match self {
            Self::Volume(owner) => state.volumes.named(owner).ok()?.and_then(|(point, _)| point.replica.machine.as_ref()),
            Self::Bucket { instance, .. } => state.home(instance),
        }
    }

    pub(super) async fn open<'opened>(&'opened self, run: &Run, docker: &'opened Docker, archives: &'opened Archives<'_>, state: &'opened Snapshot) -> Result<Source<'opened>, DeploymentError> {
        let project = &archives.operator.project;
        self.open_at(run, docker, project, state, async |kept| Directory::on_host(state, project, docker, self.owner(), kept).await).await
    }

    pub(super) async fn open_at<'opened>(
        &'opened self,
        run: &Run,
        docker: &'opened Docker,
        project: &'opened Project,
        state: &'opened Snapshot,
        directory: impl AsyncFnOnce(&Retained) -> Result<Option<PathBuf>, DeploymentError>,
    ) -> Result<Source<'opened>, DeploymentError> {
        match self {
            Self::Volume(owner) => {
                self.covered(state).ok_or_else(|| refused(owner, "another resource owns its data or archive history"))?;
                let (point, kept) = state.volumes.named(owner)?.ok_or_else(|| refused(owner, "apply its volume before using its archives"))?;
                let directory = directory(kept).await?;
                let observed = docker.volume(&kept.volume).await?;
                match (kept.refusal(point, observed.as_ref()), observed) {
                    (None, Some(observed)) => {
                        kept.matches(point, project, &observed, directory.as_deref()).ok_or_else(|| refused(owner, "its mount or volume owner changed"))?;
                        let identity = Retained { created: created(&observed), ..kept.clone() };
                        Ok(Source::Volume { docker, project, observed: Box::new(observed), identity })
                    }
                    (reason, _) => Err(refused(owner, reason.unwrap_or_else(|| "its retained volume is missing".to_owned()))),
                }
            }
            Self::Bucket { owner, instance, name, .. } => Ok(Source::Bucket { target: ServiceTarget { docker, project, stored: state.services.stored(instance)?, bound: run.parallel }, name, owner }),
        }
    }
}

impl Source<'_> {
    pub(super) async fn capture(&self) -> Result<(Timestamp, Contents, NamedTempFile), DeploymentError> {
        let file = NamedTempFile::new()?;
        let captured = Timestamp::now();
        let contents = match self {
            Self::Volume { docker, project, observed, .. } => {
                docker.archive_volume(project, observed, file.reopen()?).await?;
                Contents::Volume
            }
            Self::Bucket { target, name, .. } => {
                let archive = object_storage::connected(*target, async |server| server.storage().archive_bucket(name, file.reopen()?, target.bound).await.map_err(bucket_error)).await?;
                Contents::Bucket(archive)
            }
        };
        Ok((captured, contents, file))
    }

    async fn bucket_plan(&self, archive: &NamedTempFile) -> Result<Option<BucketRestore>, DeploymentError> {
        match self {
            Self::Volume { .. } => Ok(None),
            Self::Bucket { target, name, .. } =>
                object_storage::connected(*target, async |server| server.storage().plan_bucket_restore(name, archive.path(), target.bound).await.map(Some).map_err(bucket_error)).await,
        }
    }

    async fn extract(&self, archive: &NamedTempFile, bucket: Option<&BucketRestore>) -> Result<(), DeploymentError> {
        match self {
            Self::Volume { docker, project, observed, .. } => Ok(docker.extract_volume(project, observed, archive.reopen()?).await?),
            Self::Bucket { target, name, owner } => {
                let bucket = bucket.ok_or_else(|| refused(owner, "the saved restore has no bucket changes"))?;
                object_storage::connected(*target, async |server| server.storage().restore_bucket(name, archive.path(), bucket, target.bound).await.map(drop).map_err(bucket_error)).await
            }
        }
    }
}

pub(crate) fn archived_owner(state: &Snapshot, owner: &Address) -> Address { state.archive_owners.get(owner).cloned().unwrap_or_else(|| owner.clone()) }

pub(super) fn owns_archive(state: &Snapshot, owner: &Address) -> bool {
    let archive = state.archive_owners.get(owner).unwrap_or(owner);
    !state.volumes.archive_excluded(owner) && state.archive_owners.iter().all(|(current, original)| current == owner || original != archive)
}

pub(super) fn covered(state: &Snapshot, owner: &Address) -> bool {
    owns_archive(state, owner) && (owner.kind() != Kind::Volume || state.services.instances.values().filter_map(|held| held.volume.as_deref()).all(|volume| state.volumes.owner(volume) != Some(owner)))
}

pub(crate) fn subject(owner: &Address) -> Subject { Subject { service: owner.to_string(), name: owner.kind().to_string() } }

pub(super) fn refused(address: &Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: address.to_string(), reason: reason.into() } }

fn bucket_error(source: BucketError) -> DeploymentError {
    match source {
        BucketError::Transfer(source) => source.into(),
        BucketError::Unsupported(_) => DeploymentError::Destination { name: "bucket transfer".to_owned(), reason: source.to_string() },
        BucketError::Changed(_) | BucketError::Concurrent(_) | BucketError::Plan =>
            DeploymentError::Destination { name: "bucket transfer".to_owned(), reason: format!("{source}. Pause writers and retry. For a restore, review the remaining changes before applying them") },
        source => std::io::Error::other(source).into(),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use restoration::{DataRestoration, DataRestored};
pub(super) use restoration::{Execution, contents, latest, lost_plans, reconsider, reservation, reserved, review, revises};
pub(crate) use restoration::{Resume, affected, ensure_idle, former_until, restore_plan};
