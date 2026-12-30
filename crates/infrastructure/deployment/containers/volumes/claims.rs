use core::iter;
use core::time::Duration;
use std::fs;

use tokio::fs::File;
use tokio::io::copy;
use tokio::time::Instant;
use zirbana::app::source::ImageDigest;
use zirbana::reference::{Address, ComputeTarget, FormerAddress, Id, Kind};
use zirbana::volume::{Access, Storage, Volume};
use zirbana_kubernetes::Namespace;
use zirbana_kubernetes::claims::{self, AccessMode};
use zirbana_kubernetes::files::{Folder, OpenClaim, Room};
use zirbana_kubernetes::program::Program;
use zirbana_placement::catalog::file_tools;
use zirbana_registry::PinnedImage;

use super::require_in_place;
use crate::clusters::claim_name;
use crate::errors::refused;
use crate::operator::Operator;
use crate::state::volumes::{NamedStorage, NamedVolume, Volumes};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, RecordError};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_mins(5);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct ClaimedVolume {
    pub(crate) cluster: Id<{ Kind::Cluster }>,
    pub(crate) uid: String,
    pub(crate) claim: claims::Claim,
    namespace: Namespace,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CLAIMS]

fn requested<M>(volume: &Volume<M>) -> Result<claims::Storage, DeploymentError> {
    let refuse = |reason: String| Err(refused(&(&volume.id).into(), reason));
    match (&volume.storage, volume.size) {
        (Some(Storage::Disk(disk)), _) =>
            refuse(format!("stands on {disk}, which no cluster can mount. Leave out `storage` and state a `size`, and it gets a claim in the default storage of its cluster")),
        (Some(Storage::Filesystem(filesystem)), _) => refuse(format!("needs {filesystem}, which the engine cannot mount in a cluster yet")),
        (None, None) => refuse("states no `size`, and its claim in a cluster requests one".to_owned()),
        (None, Some(_)) if matches!(volume.access, Access::Versions(_)) => refuse("keeps published versions, which a claim of a cluster cannot hold yet".to_owned()),
        (None, Some(_)) if volume.owner.is_some() || volume.mode.is_some() => refuse("states an `owner` or a `mode`. A claim belongs to the group of the program's user, so leave both out".to_owned()),
        (None, Some(size)) => Ok(claims::Storage::Provisioned { class: None, bytes: size.0 }),
    }
}

pub(crate) fn declared<M>(volumes: &Volumes, volume: &Volume<M>) -> Result<claims::Claim, DeploymentError> {
    let access = match volume.access {
        Access::SingleMachine => AccessMode::ReadWriteOnce,
        Access::Shared | Access::Versions(_) => AccessMode::ReadWriteMany,
    };
    Ok(claims::Claim { name: claim_name(volumes, &volume.id), access, storage: requested(volume)? })
}

pub(crate) fn unsupported<M>(volume: &Volume<M>) -> Option<DeploymentError> { requested(volume).err() }

pub(crate) async fn ensure<M: Clone>(claim: &Claim, namespace: &Namespace, cluster: &Id<{ Kind::Cluster }>, volume: &Volume<M>) -> Result<(), DeploymentError> {
    let (state, owner) = (claim.state(), Address::from(&volume.id));
    let declared = declared(&state.volumes, volume)?;
    require_in_place(&state.volumes, volume, Some(ComputeTarget::from(cluster.clone())))?;
    let (name, recorded) = (declared.name.clone(), state.volumes.named.get(&volume.id));
    let known = recorded.and_then(|recorded| if let NamedStorage::Cluster { uid, .. } = &recorded.storage { Some(uid) } else { None });
    let present = namespace.claim(&name).await?.map(|present| present.uid);
    let is_replaced = known.is_some_and(|known| present.as_ref() != Some(known));
    RecordError::retained(is_replaced.then(|| format!("claim {name} in {cluster} is not the one that holds {owner}, whose data is gone or stands elsewhere")))?;
    let archive = recorded.and_then(|recorded| recorded.archive.clone()).or_else(|| state.archive_owners.get(&owner).cloned()).unwrap_or_else(|| FormerAddress::from(&volume.id));
    let provided = namespace.provide(&declared).await.map_err(|error| DeploymentError::from(error).at(owner))?;
    let storage = NamedStorage::Cluster { cluster: cluster.clone(), uid: provided.uid };
    let provided = NamedVolume { volume: name, archive: Some(archive), storage };
    claim
        .update(|next| {
            next.volumes.named.insert(volume.id.clone(), provided);
            Ok::<_, DeploymentError>(())
        })
        .await
}

// --- [FILES]

impl ClaimedVolume {
    pub(crate) async fn of(operator: &Operator<'_>, state: &Snapshot, (id, recorded): (&Id<{ Kind::Volume }>, &NamedVolume), claim: Option<&Claim>) -> Result<Option<Self>, DeploymentError> {
        let NamedStorage::Cluster { cluster, uid } = &recorded.storage else { return Ok(None) };
        let named = operator.environment.ok_or_else(|| refused(&id.into(), format!("is in {cluster}, and this command names no environment")))?;
        let volume = iter::chain(Some(named), state.declared.as_deref()).flat_map(|environment| &environment.volumes).find(|volume| volume.id == *id);
        let request = declared(&state.volumes, volume.ok_or_else(|| refused(&id.into(), "is not declared"))?)?;
        let namespace = operator.connections(named).namespace_on(cluster, state, claim).await?;
        Ok(Some(Self { cluster: cluster.clone(), uid: uid.clone(), claim: request, namespace }))
    }

    async fn opened<T>(&self, work: impl AsyncFnOnce(&OpenClaim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let ImageDigest { reference, digest } = file_tools();
        let tools = Program { image: PinnedImage::new(reference, digest.clone()), .. };
        let files = self.namespace.open_claim(&self.claim, &self.uid, &tools, Instant::now() + PATIENCE).await?;
        let worked = work(&files).await;
        let closed = files.close(Instant::now() + PATIENCE).await;
        let worked = worked?;
        closed?;
        Ok(worked)
    }

    pub(crate) async fn room(&self) -> Result<Room, DeploymentError> { self.opened(async |files| Ok(files.room().await?)).await }

    pub(crate) async fn read(&self, output: &mut File) -> Result<(), DeploymentError> {
        self.opened(async |files| {
            let mut archive = files.read(None).await?;
            copy(&mut archive, output).await?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn stage(&self, name: &Folder, needed: u64, archive: fs::File) -> Result<(), DeploymentError> {
        self.opened(async |files| Ok(files.stage(name, needed, File::from_std(archive)).await?)).await
    }

    pub(crate) async fn exchange(&self, name: &Folder) -> Result<(), DeploymentError> { self.opened(async |files| Ok(files.exchange(name, Instant::now() + PATIENCE).await?)).await }

    pub(crate) async fn discard(&self, name: &Folder) -> Result<bool, DeploymentError> { self.opened(async |files| Ok(files.discard(name).await?)).await }
}
