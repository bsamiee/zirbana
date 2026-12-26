use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::TIB;
use futures::stream::BoxStream;
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, DISK_API, Resource, ResourceType, Subscription, VIRTUAL_MACHINES};
use zirbana_accounts::{Kind, Lookup, Natives, Observation, Operation, ProviderError, Refusal, Submission, http::stated, is_same};

use super::{Attachment, Change, Disk, DiskKind, Image, Request, Snapshot, bytes};
use crate::machines::Machine;
use crate::machines::azure::{PROVIDER, VirtualMachine, command, current, enrich_listing, read_resources};
use crate::offers::azure::STANDARD_DISK;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedDisk {
    unique_id: Option<String>,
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

// --- [DISKS]

#[async_trait]
impl Kind<Subscription> for Disk {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "disks", version: DISK_API };

    fn rows<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Resource<Value>, ProviderError>> {
        let machines = read_resources::<VirtualMachine>(subscription, VIRTUAL_MACHINES, None, None);
        let is_attached = |disk: &Resource<Value>| users(disk).next().is_some();
        enrich_listing(subscription.rows(<Self as Kind<Subscription>>::ENDPOINT, lookup), is_attached, machines, |disk, machines| Ok(json!({ "attached": attachments(disk, machines) })))
    }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let managed = native.decode::<ManagedDisk>()?;
        let attached = match managed.attached {
            Some(attached) => attached,
            None => attachments(&native, &read_resources(subscription, VIRTUAL_MACHINES, Some(users(&native).collect()), None).await?),
        };
        let kind = native.sku.as_ref().and_then(|sku| Some(DiskKind { name: sku.name.clone()?, iops: managed.iops, throughput: managed.throughput }));
        native.observe(managed.unique_id, Self { bytes: bytes(managed.gibibytes), kind, attached })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let snapshot = request.source(subscription).await?;
        let kind = request.kind;
        let is_zonal = kind.and_then(|kind| kind.name.rsplit_once('_')).is_none_or(|(_, redundancy)| !is_same(PROVIDER, redundancy, "ZRS"));
        let body = json!({
            "zones": subscription.zones().filter(|_| is_zonal),
            "sku": { "name": kind.map_or(STANDARD_DISK, |kind| kind.name.as_str()) },
            "properties": {
                "diskSizeGB": PROVIDER.gibibytes::<u32>(request.bytes)?,
                "creationData": { "createOption": if snapshot.is_some() { "Copy" } else { "Empty" }, "sourceResourceId": snapshot.map(|source| source.id) },
                "publicNetworkAccess": "Disabled",
                "diskIOPSReadWrite": kind.and_then(|kind| kind.iops),
                "diskMBpsReadWrite": kind.and_then(|kind| kind.throughput),
            }
        });
        subscription.put::<Self>(&request, owner, body).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let (place, body) = match change {
            Change::Grow(bytes) => return subscription.patch(found, request, json!({ "properties": { "diskSizeGB": PROVIDER.gibibytes::<u32>(*bytes)? } })).await,
            Change::Attach(place) => {
                let unit = place.interface.map(|unit| unit.parse::<u32>().map_err(|_| PROVIDER.refuse(unit, "a disk attaches at a logical unit number"))).transpose()?;
                let caching = found.observed.bytes.is_some_and(|held| held >= 4 * TIB).then_some("None");
                (place, json!({ "dataDisksToAttach": [{ "diskId": id, "deleteOption": "Detach", "lun": unit, "caching": caching }] }))
            }
            Change::Detach(place) => (place, json!({ "dataDisksToDetach": [{ "diskId": id }] })),
        };
        let machine = current(subscription, place.machine).await?;
        let attached = machine.disks().find(|slot| slot.id.as_deref().is_some_and(|held| is_same(PROVIDER, held, id)));
        match (change, attached) {
            (Change::Detach(_), Some(slot)) if !slot.boot && place.interface.is_none_or(|wanted| slot.interface.as_deref() == Some(wanted)) => (),
            (Change::Attach(_), None) => (),
            _ => return Err(PROVIDER.refuse(id, Refusal::State("the machine's disk attachment changed"))),
        }
        command(subscription, &place.machine.identity.id, "attachDetachDataDisks", None, request, Some(&stated(body))).await
    }
}

fn users(disk: &Resource<Value>) -> impl Iterator<Item = &str> {
    disk.managed_by.iter().chain(disk.managed_by_extended.iter().flatten()).map(String::as_str).unique_by(|machine| machine.to_ascii_lowercase())
}

fn attachments(disk: &Resource<Value>, machines: &BTreeMap<String, Resource<VirtualMachine>>) -> Vec<Attachment> {
    let is_this = |held: &str| disk.id.as_deref().is_some_and(|id| is_same(PROVIDER, held, id));
    let slot = |user: &str| machines.get(&user.to_ascii_lowercase())?.properties.as_ref()?.disks().find(|held| held.id.as_deref().is_some_and(is_this))?.interface;
    users(disk).map(|user| Attachment { machine: user.to_owned(), interface: slot(user) }).collect()
}

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Subscription> for Snapshot {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "snapshots", version: DISK_API };

    async fn observe(_: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let taken = native.decode::<ManagedDisk>()?;
        let observed = Self { bytes: bytes(taken.gibibytes), source: taken.creation_data.and_then(|data| data.source_resource_id), created_at: taken.time_created };
        let found = native.observe(taken.unique_id, observed)?;
        let failure = found.failure.or_else(|| taken.copy_completion_error.map(|failure| failure.error_message));
        Ok(Observation { ready: found.ready && failure.is_none() && taken.snapshot_access_state != Some(SnapshotAccess::Pending), failure, ..found })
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
        subscription.put::<Self>(&disk, owner, body).await
    }
}

// --- [IMAGES]

#[async_trait]
impl Kind<Subscription> for Image {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "images", version: COMPUTE_API };

    async fn observe(_: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let size = native.properties.as_ref().and_then(|image| image.pointer("/storageProfile/osDisk/diskSizeGB")?.as_u64());
        let observed = Self { architecture: Some(Arch::Amd64), minimum_disk_bytes: bytes(size), created_at: None };
        let id = native.id.clone();
        native.observe(id, observed)
    }

    async fn create(subscription: &Subscription, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        let source = current(subscription, machine).await?;
        let view = match (source.security_profile.get("securityType").and_then(Value::as_str), source.instance_view) {
            _ if machine.observed.hardware.architectures.contains(&Arch::ARM64) => Err(Refusal::Unsupported("a managed image holds no Arm machine. Capture it in an Azure Compute Gallery")),
            (Some("TrustedLaunch" | "ConfidentialVM"), _) => Err(Refusal::Unsupported(
                "a managed image holds only a machine of security type `Standard`. Launch it so, change it before it is generalized, or capture it in an Azure Compute Gallery",
            )),
            (_, Some(view)) if view.has("OSState/generalized") => Ok(view),
            _ => Err(Refusal::State("an image is captured from a stopped and generalized virtual machine, which never starts again")),
        }
        .map_err(|refusal| PROVIDER.refuse(id, refusal))?;
        let body = json!({
            "location": machine.location.region,
            "properties": { "sourceVirtualMachine": { "id": id }, "hyperVGeneration": view.hyper_v_generation }
        });
        subscription.put::<Self>(&machine, owner, body).await
    }
}
