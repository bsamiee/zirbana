use core::num::NonZero;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use bytesize::ByteSize;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{DISK_API, Resource, ResourceType, Subscription};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Collection, Lookup, Observation, Operation, Owner, ProviderError, Submission, Supplier, is_same};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot, gibibytes};
use crate::machines::Machine;
use crate::machines::azure::{PROVIDER, command};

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
}

impl ManagedDisk {
    fn bytes(&self) -> Option<u64> { self.gibibytes.map(|size| ByteSize::gib(size).as_u64()) }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreationData {
    source_resource_id: Option<String>,
}

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Collection<Subscription> for Disk {
    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "disks", version: DISK_API, expand: None };

    async fn observe(subscription: &Subscription, id: String, native: Resource<Value>) -> Result<Option<Observation<Self>>, ProviderError> {
        let managed = native.decode::<ManagedDisk>()?;
        let users = native.managed_by.iter().chain(native.managed_by_extended.iter().flatten()).unique_by(|machine| machine.to_ascii_lowercase());
        let attached = join_all(users.map(async |machine| {
            let holder = Supplier::<Machine>::find(subscription, Lookup::Id(machine)).await?;
            let held = holder.and_then(|holder| holder.observed.disks.into_iter().find(|disk| disk.id.as_deref().is_some_and(|held| is_same(PROVIDER, held, &id))));
            Ok(Attachment { machine: machine.clone(), interface: held.and_then(|disk| disk.interface) })
        }));
        let kind = native.sku.as_ref().and_then(|sku| Some(DiskKind { name: sku.name.clone()?, iops: managed.iops, throughput: managed.throughput }));
        let observed = Self { bytes: managed.bytes(), kind, attached: attached.await.into_iter().collect::<Result<_, ProviderError>>()? };
        native.observe(managed.unique_id, managed.provisioning_state.as_ref(), observed)
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        if let Some(source) = request.snapshot {
            let found = Supplier::<Snapshot>::find(subscription, Lookup::Id(&source.id)).await?;
            let is_unchanged = found.is_some_and(|found| found.ready && is_same(PROVIDER, &found.identity.immutable, &source.immutable));
            is_unchanged.ok_or_else(|| PROVIDER.refuse(&source.id, "the source snapshot changed or is still being created"))?;
        }
        let kind = request.kind;
        let body = json!({
            "location": subscription.region()?,
            "tags": { (Owner::KEY): owner },
            "zones": subscription.zones(),
            "sku": kind.map(|kind| json!({ "name": kind.name })),
            "properties": {
                "diskSizeGB": gibibytes::<u32>(PROVIDER, request.bytes)?,
                "creationData": { "createOption": if request.snapshot.is_some() { "Copy" } else { "Empty" }, "sourceResourceId": request.snapshot.map(|source| &source.id) },
                "publicNetworkAccess": "Disabled",
                "diskIOPSReadWrite": kind.and_then(|kind| kind.iops),
                "diskMBpsReadWrite": kind.and_then(|kind| kind.throughput),
            }
        });
        subscription.put::<Self>(&Lookup::Owner(owner).name("resource"), owner, body).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let (place, body) = match change {
            Change::Grow(bytes) => return subscription.patch(found, request, json!({ "properties": { "diskSizeGB": gibibytes::<u32>(PROVIDER, *bytes)? } })).await,
            Change::Attach(place) => {
                let unit = place.interface.map(str::parse::<u32>).transpose().map_err(ProviderError::sdk(PROVIDER, "read the logical unit number"))?;
                (place, json!({ "dataDisksToAttach": [{ "diskId": id, "deleteOption": "Detach", "lun": unit }] }))
            }
            Change::Detach(place) => (place, json!({ "dataDisksToDetach": [{ "diskId": id }] })),
        };
        command(subscription, &place.machine.identity.id, "attachDetachDataDisks", request, Some(&stated(body))).await
    }
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Collection<Subscription> for Snapshot {
    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "snapshots", version: DISK_API, expand: None };

    async fn observe(_: &Subscription, _: String, native: Resource<Value>) -> Result<Option<Observation<Self>>, ProviderError> {
        let taken = native.decode::<ManagedDisk>()?;
        let observed = Self { bytes: taken.bytes(), source: taken.creation_data.and_then(|data| data.source_resource_id), created_at: taken.time_created };
        native.observe(taken.unique_id, taken.provisioning_state.as_ref(), observed)
    }

    async fn create(subscription: &Subscription, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({
            "location": subscription.region()?,
            "tags": { (Owner::KEY): owner },
            "properties": {
                "creationData": { "createOption": "Copy", "sourceResourceId": disk.identity.id },
                "networkAccessPolicy": "DenyAll",
                "publicNetworkAccess": "Disabled",
            }
        });
        subscription.put::<Self>(&Lookup::Owner(owner).name("resource"), owner, body).await
    }
}
