use core::num::NonZero;

use bytesize::TIB;
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{PROVIDER, Resource, ResourceIndex, ResourceType, Subscription, VIRTUAL_MACHINES};
use zirbana_accounts::{Condition, Kind, Observation, Operation, ProviderError, Refusal, Submission, gone};

use super::{Change, Disk, Image, ImageRequest, Snapshot, bytes};
use crate::attachments::Change::{Attach, Detach};
use crate::attachments::{Attachment, GuestDevice};
use crate::hardware::DiskKind;
use crate::machines::Machine;
use crate::machines::azure::{DISKS, IMAGES, VirtualMachine};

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

impl Kind<Subscription> for Disk {
    type Native = Resource<ManagedDisk>;
    type Related = ResourceIndex<VirtualMachine>;

    const ENDPOINT: ResourceType = DISKS;

    async fn related(subscription: &Subscription, disks: &[Resource<ManagedDisk>]) -> Result<Self::Related, ProviderError> {
        subscription.related(VIRTUAL_MACHINES, disks.iter().flat_map(users).map(str::to_owned).collect()).await
    }

    fn observe(_: &Subscription, native: Resource<ManagedDisk>, machines: &Self::Related) -> Result<Observation<Self>, ProviderError> {
        let guest = |unit: &String| GuestDevice { links: ["/dev/disk/azure/data/by-lun/", "/dev/disk/azure/scsi1/lun"].map(|prefix| format!("{prefix}{unit}").into()).into(), .. };
        let attachment = |user: &str| {
            let (id, machine) = (native.id.as_deref().unwrap_or_default(), machines.get(user).map(|machine| &machine.properties));
            let interface = machine.and_then(|machine| machine.disks().find(|slot| slot.id.as_deref().is_some_and(|held| held.eq_ignore_ascii_case(id)))?.interface);
            let device = interface.as_ref().map(guest);
            Attachment { machine: user.to_owned(), immutable: machine.and_then(|machine| machine.vm_id.clone()), interface, device, .. }
        };
        let attached = users(&native).map(attachment).collect();
        let (native, managed) = native.into_parts();
        let kind = native.sku.as_ref().and_then(|sku| Some(DiskKind { name: sku.name.clone()?, iops: managed.iops, throughput: managed.throughput }));
        native.observe(managed.unique_id, Self { bytes: bytes(managed.gibibytes), kind, attached, .. })
    }

    async fn create(subscription: &Subscription, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let kind = request.kind;
        let is_zonal = kind.and_then(|kind| kind.name.rsplit_once('_')).is_none_or(|(_, redundancy)| !redundancy.eq_ignore_ascii_case("ZRS"));
        let body = json!({
            "zones": subscription.zones().filter(|_| is_zonal),
            "sku": { "name": kind.map_or(STANDARD_DISK, |kind| kind.name.as_str()) },
            "properties": {
                "diskSizeGB": PROVIDER.gibibytes::<u32>(request.bytes)?,
                "creationData": request.snapshot.map_or_else(|| json!({ "createOption": "Empty" }), |source| json!({ "createOption": "Copy", "sourceResourceId": source.identity.id })),
                "publicNetworkAccess": "Disabled",
                "diskIOPSReadWrite": kind.and_then(|kind| kind.iops),
                "diskMBpsReadWrite": kind.and_then(|kind| kind.throughput),
            }
        });
        subscription.put::<Self>(&request, owner, body).await
    }

    async fn apply(subscription: &Subscription, disk: &Observation<Self>, change: &Self::Change<'_>, request: Uuid) -> Result<Operation, ProviderError> {
        let id = &disk.identity.id;
        match change {
            Change::Grow(bytes) => subscription.patch(disk, request, json!({ "properties": { "diskSizeGB": PROVIDER.gibibytes::<u32>(*bytes)? } })).await,
            Change::Attachment(Attach { to, .. }) => {
                let unit = to.interface.map(|unit| unit.parse::<u32>().map_err(|_| PROVIDER.refuse(unit, "a disk attaches at a logical unit number"))).transpose()?;
                let caching = disk.observed.bytes.is_some_and(|bytes| bytes >= 4 * TIB).then_some("None");
                Machine::current(subscription, to.machine).await?;
                let body = json!({ "dataDisksToAttach": [{ "diskId": id, "deleteOption": "Detach", "lun": unit, "caching": caching }] });
                subscription.act::<Machine>(&to.machine.identity.id, "attachDetachDataDisks", &[], request, Some(&body)).await
            }
            Change::Attachment(Detach { from, halted }) => {
                let body = json!({ "dataDisksToDetach": [{ "diskId": id, "detachOption": halted.map(|_| "ForceDetach") }] });
                gone(subscription.act::<Machine>(&from.machine, "attachDetachDataDisks", &[], request, Some(&body)).await)
            }
        }
    }
}

fn users(disk: &Resource<ManagedDisk>) -> impl Iterator<Item = &str> {
    disk.managed_by.iter().chain(disk.managed_by_extended.iter().flatten()).map(String::as_str).unique_by(|machine| machine.to_ascii_lowercase())
}

// --- [SNAPSHOTS]

impl Kind<Subscription> for Snapshot {
    type Native = Resource<ManagedDisk>;

    const ENDPOINT: ResourceType = ResourceType { name: "snapshots", ..DISKS };

    fn observe(_: &Subscription, native: Resource<ManagedDisk>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (native, ManagedDisk { unique_id, time_created, gibibytes, creation_data, snapshot_access_state, copy_completion_error, .. }) = native.into_parts();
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

    async fn create(subscription: &Subscription, disk: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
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

impl Kind<Subscription> for Image {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = IMAGES;

    fn observe(_: &Subscription, native: Resource<Value>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (native, image) = native.into_parts();
        let size = image.pointer("/storageProfile/osDisk/diskSizeGB").and_then(Value::as_u64);
        let (id, observed) = (native.id.clone(), Self { architecture: Some(Arch::Amd64), minimum_disk_bytes: bytes(size), created_at: None });
        native.observe(id, observed)
    }

    fn check(_: &Subscription, ImageRequest { machine, .. }: &ImageRequest<'_>) -> Result<(), ProviderError> {
        let is_arm = machine.observed.hardware.architectures.contains(&Arch::ARM64);
        (!is_arm).ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::Unsupported("a managed image holds no Arm machine. Capture it in an Azure Compute Gallery")))
    }

    async fn create(subscription: &Subscription, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let ImageRequest { machine, .. } = request;
        let id = &machine.identity.id;
        let source = Machine::current(subscription, machine).await?.properties;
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
        subscription.put::<Self>(&request, owner, body).await
    }
}
