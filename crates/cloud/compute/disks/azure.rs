use core::future::ready;
use core::num::NonZero;

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use bytesize::ByteSize;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, Subscription};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, ProviderError, Replay, Submission, Supplier, is_same};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot, gibibytes};
use crate::machines::Machine;
use crate::machines::azure::{CONCURRENT_READS, DISKS, PROVIDER, SNAPSHOTS, command};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedDisk {
    unique_id: Option<String>,
    provisioning_state: Option<PollerStatus>,
    time_created: Option<Timestamp>,
    #[serde(rename = "diskSizeGB")]
    disk_size_gb: Option<u64>,
    #[serde(rename = "diskIOPSReadWrite")]
    iops: Option<NonZero<u32>>,
    #[serde(rename = "diskMBpsReadWrite")]
    throughput: Option<NonZero<u32>>,
    creation_data: Option<CreationData>,
}

impl ManagedDisk {
    fn bytes(&self) -> Option<u64> { self.disk_size_gb.map(|size| ByteSize::gib(size).as_u64()) }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreationData {
    source_resource_id: Option<String>,
}

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Supplier<Disk> for Subscription {
    fn list(&self) -> Discovery<'_, Disk> { self.list::<ManagedDisk>(DISKS).map_ok(move |native| observe(self, native)).try_buffered(CONCURRENT_READS).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> {
        match self.find::<ManagedDisk>(DISKS, lookup, None).await? {
            Some(native) => observe(self, native).await.map(Some),
            None => Ok(None),
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let source = match request.snapshot {
            Some(source) => {
                let found = Supplier::<Snapshot>::find(self, Lookup::Id(&source.id)).await?;
                let is_unchanged = found.is_some_and(|found| found.ready && is_same(PROVIDER, &found.identity.immutable, &source.immutable));
                is_unchanged.ok_or_else(|| PROVIDER.refuse(&source.id, "the source snapshot changed or is still being created"))?;
                json!({ "createOption": "Copy", "sourceResourceId": source.id })
            }
            None => json!({ "createOption": "Empty" }),
        };
        let kind = request.kind;
        let properties = json!({
            "diskSizeGB": gibibytes::<u32>(PROVIDER, request.bytes)?,
            "creationData": source,
            "publicNetworkAccess": "Disabled",
            "diskIOPSReadWrite": kind.and_then(|kind| kind.iops),
            "diskMBpsReadWrite": kind.and_then(|kind| kind.throughput),
        });
        let body = json!({ "zones": self.zones(), "sku": kind.map(|kind| json!({ "name": kind.name })), "properties": properties });
        self.create(DISKS, &Lookup::Owner(owner).name("resource"), owner, body).await
    }

    async fn mark(&self, found: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.mark(DISKS, &found.identity.id, owner).await }

    async fn apply(&self, found: &Observation<Disk>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Grow(bytes) => {
                let body = json!({ "properties": { "diskSizeGB": gibibytes::<u32>(PROVIDER, *bytes)? } });
                self.change(DISKS, Method::Patch, found, request, Some(&body)).await
            }
            Change::Attach(place) => {
                let unit = place.interface.map(str::parse::<u32>).transpose().map_err(ProviderError::sdk(PROVIDER, "read the logical unit number"))?;
                let settings = match unit {
                    Some(unit) => json!({ "diskId": id, "deleteOption": "Detach", "lun": unit }),
                    None => json!({ "diskId": id, "deleteOption": "Detach" }),
                };
                command(self, &place.machine.identity.id, "attachDetachDataDisks", request, Some(&json!({ "dataDisksToAttach": [settings] }))).await
            }
            Change::Detach(place) => command(self, &place.machine.identity.id, "attachDetachDataDisks", request, Some(&json!({ "dataDisksToDetach": [{ "diskId": id }] }))).await,
        }
    }

    async fn delete(&self, found: &Observation<Disk>, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.change(DISKS, Method::Delete, found, request, None).await }
}

async fn observe(subscription: &Subscription, native: Resource<ManagedDisk>) -> Result<Observation<Disk>, ProviderError> {
    let id = native.id.clone().unwrap_or_default();
    let users = native.managed_by.iter().chain(&native.managed_by_extended).unique_by(|machine| machine.to_ascii_lowercase());
    let attached = join_all(users.map(async |machine| {
        let holder = Supplier::<Machine>::find(subscription, Lookup::Id(machine)).await?;
        let held = holder.and_then(|holder| holder.observed.disks.into_iter().find(|disk| disk.id.as_deref().is_some_and(|held| is_same(PROVIDER, held, &id))));
        Ok(Attachment { machine: machine.clone(), interface: held.and_then(|disk| disk.interface) })
    }));
    let attached = attached.await.into_iter().collect::<Result<Vec<_>, ProviderError>>()?;
    native.observe(|native, disk| {
        let kind = native.sku.as_ref().and_then(|sku| Some(DiskKind { name: sku.name.clone()?, iops: disk.iops, throughput: disk.throughput }));
        Some((disk.unique_id.clone()?, disk.provisioning_state.clone(), Disk { bytes: disk.bytes(), kind, attached }))
    })
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Supplier<Snapshot> for Subscription {
    fn list(&self) -> Discovery<'_, Snapshot> { self.list::<ManagedDisk>(SNAPSHOTS).and_then(|native| ready(observe_snapshot(native))).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Snapshot>>, ProviderError> { self.find::<ManagedDisk>(SNAPSHOTS, lookup, None).await?.map(observe_snapshot).transpose() }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let source = json!({ "createOption": "Copy", "sourceResourceId": disk.identity.id });
        let properties = json!({ "creationData": source, "networkAccessPolicy": "DenyAll", "publicNetworkAccess": "Disabled" });
        self.create(SNAPSHOTS, &Lookup::Owner(owner).name("resource"), owner, json!({ "properties": properties })).await
    }

    async fn mark(&self, found: &Observation<Snapshot>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.mark(SNAPSHOTS, &found.identity.id, owner).await }

    async fn delete(&self, found: &Observation<Snapshot>, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.change(SNAPSHOTS, Method::Delete, found, request, None).await }
}

fn observe_snapshot(native: Resource<ManagedDisk>) -> Result<Observation<Snapshot>, ProviderError> {
    native.observe(|_, disk| {
        let source = disk.creation_data.as_ref().and_then(|source| source.source_resource_id.clone());
        Some((disk.unique_id.clone()?, disk.provisioning_state.clone(), Snapshot { bytes: disk.bytes(), source, created_at: disk.time_created }))
    })
}
