use core::time::Duration;

use tokio::time::Instant;
use zirbana::app::source::ImageDigest;
use zirbana::declaration::Lookup;
use zirbana::reference::{Address, ComputeTarget, FormerAddress, Id, Kind};
use zirbana::volume::{Access, Storage, Volume};
use zirbana_kubernetes::Namespace;
use zirbana_kubernetes::claims::{self, AccessMode};
use zirbana_kubernetes::files::{Folder, OpenClaim};
use zirbana_kubernetes::program::Program;
use zirbana_placement::catalog::file_tools;
use zirbana_registry::PinnedImage;

use super::require_in_place;
use crate::clusters::claim_name;
use crate::errors::refused;
use crate::operator::{Claimed, Operator};
use crate::state::volumes::{NamedVolume, Place, Volumes};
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

impl Claimed<'_> {
    pub(crate) async fn provide_claim<M: Clone>(&self, cluster: &Id<{ Kind::Cluster }>, volume: &Volume<M>) -> Result<(), DeploymentError> {
        let (state, owner) = (self.state(), Address::from(&volume.id));
        let namespace = self.namespace(cluster).await?;
        let declared = declared(&state.volumes, volume)?;
        require_in_place(&state.volumes, volume, Some(ComputeTarget::from(cluster.clone())))?;
        let (name, recorded) = (declared.name.clone(), state.volumes.named.get(&volume.id));
        let known = recorded.and_then(NamedVolume::claim).map(|(_, uid)| uid);
        let present = namespace.claim(&name).await?.map(|present| present.uid);
        let is_replaced = known.is_some_and(|known| present.as_deref() != Some(known));
        RecordError::retained(is_replaced.then(|| format!("claim {name} in {cluster} is not the one that holds {owner}, whose data is gone or stands elsewhere")))?;
        let archive = recorded.and_then(|recorded| recorded.archive.clone()).or_else(|| state.archive_owners.get(&owner).cloned()).unwrap_or_else(|| FormerAddress::from(&volume.id));
        let provided = namespace.provide(&declared).await.map_err(|error| DeploymentError::from(error).at(owner))?;
        let claimed = NamedVolume { volume: name, archive: Some(archive), place: Place::Claim { uid: provided.uid }, on: [cluster.clone().into()].into() };
        self.claim.record_volume(&volume.id, claimed).await
    }
}

// --- [FILES]

impl Operator<'_> {
    pub(crate) async fn claimed_volume(&self, state: &Snapshot, id: &Id<{ Kind::Volume }>, claim: Option<&Claim>) -> Result<Option<ClaimedVolume>, DeploymentError> {
        let Some((cluster, uid)) = state.volumes.named.get(id).and_then(NamedVolume::claim) else { return Ok(None) };
        let volume = self.find::<Volume>(id).or_else(|| state.declared.as_deref()?.volumes.find(id));
        let request = declared(&state.volumes, volume.ok_or_else(|| refused(&id.into(), "is not declared"))?)?;
        let namespace = self.namespace_behind(claim, cluster, state).await?;
        Ok(Some(ClaimedVolume { cluster: cluster.clone(), uid: uid.to_owned(), claim: request, namespace }))
    }
}

impl ClaimedVolume {
    pub(crate) async fn opened<T>(&self, work: impl AsyncFnOnce(&OpenClaim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let ImageDigest { reference, digest } = file_tools();
        let tools = Program { image: PinnedImage::new(reference, digest.clone()), .. };
        let files = self.namespace.open_claim(&self.claim, &self.uid, &tools, Instant::now() + PATIENCE).await?;
        let worked = work(&files).await;
        let closed = files.close(Instant::now() + PATIENCE).await;
        let worked = worked?;
        closed?;
        Ok(worked)
    }

    pub(crate) async fn exchange(&self, name: &Folder) -> Result<(), DeploymentError> { self.opened(async |files| Ok(files.exchange(name, Instant::now() + PATIENCE).await?)).await }

    pub(crate) async fn discard(&self, name: &Folder) -> Result<bool, DeploymentError> { self.opened(async |files| Ok(files.discard(name).await?)).await }
}
