use core::num::NonZero;

use async_trait::async_trait;
use bytesize::TIB;
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, ResourceIndex, ResourceType, Subscription, VIRTUAL_MACHINES};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Observation, Operation, Ownership, ProviderError, Refusal, Submission};

use super::{Change, Disk, Image, Request, Snapshot, bytes, slot};
use crate::attachments::{self, Attachment, GuestDevice};
use crate::hardware::DiskKind;
use crate::machines::Machine;
use crate::machines::azure::{DISKS, IMAGES, PROVIDER, VirtualMachine};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const STANDARD_DISK: &str = "Standard_LRS";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedDisk {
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
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreationData {
    source_resource_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
enum SnapshotAccess {
    Pending,
    #[serde(other)]
    Usable,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CopyFailure {
    error_message: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISKS]

#[async_trait]
impl Kind<Subscription> for Disk {
    type Native = Resource<ManagedDisk>;
    type Related = ResourceIndex<VirtualMachine>;

    const ENDPOINT: ResourceType = DISKS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    async fn related(subscription: &Subscription, disks: &[Resource<ManagedDisk>]) -> Result<Self::Related, ProviderError> {
        subscription.related(VIRTUAL_MACHINES, disks.iter().flat_map(users).map(str::to_owned).collect()).await
    }

    fn observe(_: &Subscription, native: Resource<ManagedDisk>, machines: &Self::Related) -> Result<Observation<Self>, ProviderError> {
        let guest = |unit: &String| GuestDevice { links: ["/dev/disk/azure/data/by-lun/", "/dev/disk/azure/scsi1/lun"].map(|prefix| format!("{prefix}{unit}").into()).into(), .. };
        let attachment = |user: &str| {
            let id = native.id.as_deref().unwrap_or_default();
            let interface = machines.properties(user).and_then(|machine| machine.disks().find(|slot| slot.id.as_deref().is_some_and(|held| held.eq_ignore_ascii_case(id)))?.interface);
            let device = interface.as_ref().map(guest);
            Attachment { machine: user.to_owned(), interface, device, .. }
        };
        let attached = users(&native).map(attachment).collect();
        let (native, managed) = native.into_parts()?;
        let kind = native.sku.as_ref().and_then(|sku| Some(DiskKind { name: sku.name.clone()?, iops: managed.iops, throughput: managed.throughput }));
        native.observe(managed.unique_id, Self { bytes: bytes(managed.gibibytes), kind, attached, .. })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let snapshot = request.source(subscription).await?;
        let kind = request.kind;
        let is_zonal = kind.and_then(|kind| kind.name.rsplit_once('_')).is_none_or(|(_, redundancy)| !redundancy.eq_ignore_ascii_case("ZRS"));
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

    async fn apply(subscription: &Subscription, disk: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Operation, ProviderError> {
        const REATTACHED: Refusal = Refusal::State("the machine's disk attachment changed");
        let id = &disk.identity.id;
        let change = match change {
            Change::Grow(bytes) => return subscription.patch(disk, request, json!({ "properties": { "diskSizeGB": PROVIDER.gibibytes::<u32>(*bytes)? } })).await,
            Change::Attachment(change) => change,
        };
        let Some(machine) = change.server(subscription).await? else { return Ok(Operation::default()) };
        let held = slot(&machine, id);
        let body = match change {
            attachments::Change::Attach { to, .. } => {
                let unit = to.interface.map(|unit| unit.parse::<u32>().map_err(|_| PROVIDER.refuse(unit, "a disk attaches at a logical unit number"))).transpose()?;
                let caching = disk.observed.bytes.is_some_and(|bytes| bytes >= 4 * TIB).then_some("None");
                held.is_none().ok_or_else(|| PROVIDER.refuse(id, REATTACHED))?;
                json!({ "dataDisksToAttach": [{ "diskId": id, "deleteOption": "Detach", "lun": unit, "caching": caching }] })
            }
            attachments::Change::Detach(_) | attachments::Change::Release(_) => {
                let is_there = held.is_some_and(|held| !held.boot && change.place().interface.is_none_or(|unit| held.interface == Some(unit)));
                is_there.ok_or_else(|| PROVIDER.refuse(id, REATTACHED))?;
                json!({ "dataDisksToDetach": [{ "diskId": id, "detachOption": matches!(change, attachments::Change::Release(_)).then_some("ForceDetach") }] })
            }
        };
        subscription.act::<Machine>(&machine.identity.id, "attachDetachDataDisks", &[], request, Some(&body)).await
    }
}

fn users(disk: &Resource<ManagedDisk>) -> impl Iterator<Item = &str> {
    disk.managed_by.iter().chain(disk.managed_by_extended.iter().flatten()).map(String::as_str).unique_by(|machine| machine.to_ascii_lowercase())
}

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Subscription> for Snapshot {
    type Native = Resource<ManagedDisk>;

    const ENDPOINT: ResourceType = ResourceType { name: "snapshots", ..DISKS };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn observe(_: &Subscription, native: Resource<ManagedDisk>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (native, ManagedDisk { unique_id, time_created, gibibytes, creation_data, snapshot_access_state, copy_completion_error, .. }) = native.into_parts()?;
        let kind = native.sku.as_ref().and_then(|sku| sku.name.clone());
        let observed = Self { bytes: bytes(gibibytes), kind, source: creation_data.and_then(|data| data.source_resource_id), created_at: time_created };
        let observation = native.observe(unique_id, observed)?;
        let condition = match (observation.condition, copy_completion_error, snapshot_access_state) {
            (Condition::Ready | Condition::Pending, Some(failure), _) => Condition::Failed(failure.error_message),
            (Condition::Ready, None, Some(SnapshotAccess::Pending)) => Condition::Pending,
            (condition, ..) => condition,
        };
        Ok(Observation { condition, ..observation })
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

    const ENDPOINT: ResourceType = IMAGES;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn observe(_: &Subscription, native: Resource<Value>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let size = native.properties.as_ref().and_then(|image| image.pointer("/storageProfile/osDisk/diskSizeGB")?.as_u64());
        let observed = Self { architecture: Some(Arch::Amd64), minimum_disk_bytes: bytes(size), created_at: None };
        let id = native.id.clone();
        native.observe(id, observed)
    }

    fn check(_: &Subscription, machine: &&Observation<Machine>) -> Result<(), ProviderError> {
        let is_arm = machine.observed.hardware.architectures.contains(&Arch::ARM64);
        (!is_arm).ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::Unsupported("a managed image holds no Arm machine. Capture it in an Azure Compute Gallery")))
    }

    async fn create(subscription: &Subscription, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        let (_, source) = Machine::current(subscription, machine).await?.into_parts()?;
        let view = match (source.security_profile.get("securityType").and_then(Value::as_str), &source.instance_view) {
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
