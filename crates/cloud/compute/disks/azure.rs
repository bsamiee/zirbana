use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use bytesize::TIB;
use futures::stream::BoxStream;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{DISK_API, Resource, ResourceType, Subscription};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Kind, Lookup, Natives, Observation, Operation, Owner, ProviderError, Submission, is_same};

use super::{Attachment, Change, Disk, DiskKind, Placement, Request, Snapshot, bytes, check_source};
use crate::machines::azure::{PROVIDER, VIRTUAL_MACHINES, VirtualMachine, command, joined, read};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedDisk {
    unique_id: Option<String>,
    provisioning_state: Option<PollerStatus>,
    time_created: Option<Timestamp>,
    #[serde(rename = "diskSizeGB")]
    gibibytes: Option<u64>,
    #[serde(rename = "diskIOPSReadWrite")]
    iops: Option<NonZero<u32>>,
    #[serde(rename = "diskMBpsReadWrite")]
    throughput: Option<NonZero<u32>>,
    creation_data: Option<CreationData>,
    snapshot_access_state: Option<SnapshotAccess>,
    copy_completion_error: Option<CopyFailure>,
    attached: Option<Vec<Attachment>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreationData {
    source_resource_id: Option<String>,
}

#[derive(PartialEq, Eq, Deserialize)]
enum SnapshotAccess {
    Pending,
    #[serde(other)]
    Usable,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CopyFailure {
    error_message: String,
}

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Disk {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "disks", version: DISK_API };

    fn rows<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Resource<Value>, ProviderError>> {
        let machines = read::<VirtualMachine>(subscription, VIRTUAL_MACHINES, None, None);
        let is_attached = |disk: &Resource<Value>| users(disk).next().is_some();
        joined(subscription.rows(<Self as Kind<Subscription>>::ENDPOINT, lookup), is_attached, machines, |disk, machines| Ok(json!({ "attached": attachments(disk, machines) })))
    }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let managed = native.decode::<ManagedDisk>()?;
        let attached = match managed.attached {
            Some(attached) => attached,
            None => attachments(&native, &read(subscription, VIRTUAL_MACHINES, Some(users(&native).collect()), None).await?),
        };
        let kind = native.sku.as_ref().and_then(|sku| Some(DiskKind { name: sku.name.clone()?, iops: managed.iops, throughput: managed.throughput }));
        native.observe(managed.unique_id, managed.provisioning_state.as_ref(), Self { bytes: bytes(managed.gibibytes), kind, attached })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        check_source(subscription, request.snapshot).await?;
        let kind = request.kind;
        let is_zonal = kind.and_then(|kind| kind.name.rsplit_once('_')).is_none_or(|(_, redundancy)| !is_same(PROVIDER, redundancy, "ZRS"));
        let body = json!({
            "zones": subscription.zones().filter(|_| is_zonal),
            "sku": kind.map(|kind| json!({ "name": kind.name })),
            "properties": {
                "diskSizeGB": PROVIDER.gibibytes::<u32>(request.bytes)?,
                "creationData": { "createOption": if request.snapshot.is_some() { "Copy" } else { "Empty" }, "sourceResourceId": request.snapshot.map(|source| &source.id) },
                "publicNetworkAccess": "Disabled",
                "diskIOPSReadWrite": kind.and_then(|kind| kind.iops),
                "diskMBpsReadWrite": kind.and_then(|kind| kind.throughput),
            }
        });
        subscription.put::<Self>(&Owner::name("resource", owner), owner, body).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Grow(bytes) => subscription.patch(found, request, json!({ "properties": { "diskSizeGB": PROVIDER.gibibytes::<u32>(*bytes)? } })).await,
            Change::Attach(place) => {
                let unit = place.interface.map(|unit| unit.parse::<u32>().map_err(|_| PROVIDER.refuse(unit, "a disk attaches at a logical unit number"))).transpose()?;
                let caching = found.observed.bytes.is_some_and(|held| held >= 4 * TIB).then_some("None");
                exchange(subscription, place, request, json!({ "dataDisksToAttach": [{ "diskId": id, "deleteOption": "Detach", "lun": unit, "caching": caching }] })).await
            }
            Change::Detach(place) => exchange(subscription, place, request, json!({ "dataDisksToDetach": [{ "diskId": id }] })).await,
        }
    }
}

async fn exchange(subscription: &Subscription, place: &Placement<'_>, request: Uuid, disks: Value) -> Result<Option<Operation>, ProviderError> {
    command(subscription, &place.machine.identity.id, "attachDetachDataDisks", None, request, Some(&stated(disks))).await
}

fn users(disk: &Resource<Value>) -> impl Iterator<Item = &str> {
    disk.managed_by.iter().chain(disk.managed_by_extended.iter().flatten()).map(String::as_str).unique_by(|machine| machine.to_ascii_lowercase())
}

fn attachments(disk: &Resource<Value>, machines: &BTreeMap<String, Resource<VirtualMachine>>) -> Vec<Attachment> {
    let is_this = |held: &str| disk.id.as_deref().is_some_and(|id| is_same(PROVIDER, held, id));
    let slot = |user: &str| machines.get(&user.to_ascii_lowercase())?.properties.as_ref()?.disks().find(|held| held.id.as_deref().is_some_and(is_this))?.interface;
    users(disk).map(|user| Attachment { machine: user.to_owned(), interface: slot(user) }).collect()
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Snapshot {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "snapshots", version: DISK_API };

    async fn observe(_: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let taken = native.decode::<ManagedDisk>()?;
        let observed = Self { bytes: bytes(taken.gibibytes), source: taken.creation_data.and_then(|data| data.source_resource_id), created_at: taken.time_created };
        let found = native.observe(taken.unique_id, taken.provisioning_state.as_ref(), observed)?;
        let failure = found.failure.or_else(|| taken.copy_completion_error.map(|failure| failure.error_message));
        Ok(Observation { ready: found.ready && taken.snapshot_access_state != Some(SnapshotAccess::Pending), failure, ..found })
    }

    async fn create(subscription: &Subscription, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({
            "location": disk.location.region,
            "properties": {
                "creationData": { "createOption": "Copy", "sourceResourceId": disk.identity.id },
                "incremental": true,
                "networkAccessPolicy": "DenyAll",
                "publicNetworkAccess": "Disabled",
            }
        });
        subscription.put::<Self>(&Owner::name("resource", owner), owner, body).await
    }
}
