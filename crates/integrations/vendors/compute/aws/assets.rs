use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{Address, Image, ImageState, Instance, Snapshot, SnapshotState, Volume, VolumeAttachmentState, VolumeModificationState, VolumeState};
use aws_types::request_id::RequestId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::machine::assets::{AddressFamily, DiskSlot};
use zirbana_document::provider::aws::Ec2;

use super::{addresses, existing, location, storage};
use crate::account::Provider;
use crate::compute::ALLOCATION_LABEL;
use crate::compute::assets::{Attachment, Change, Details, Identity, Kind, Lookup, Object, Receipt, Resource, gibibytes, resource};
use crate::compute::lifecycle::{self, OwnedInstance};
use crate::error::{VendorsError, aws_error, aws_mutation, sdk};

pub(in crate::compute) async fn find(client: &Client, spec: &Ec2, object: Object<'_>, lookup: Lookup<'_>) -> Result<Option<Resource>, VendorsError> {
    match object {
        Object::Disk =>
            lookup
                .observe(
                    async |id| storage::find_volume(client, id).await,
                    async |attempt| storage::recover_volume(client, attempt).await,
                    |volume| {
                        spec.zone
                            .as_deref()
                            .is_none_or(|zone| volume.availability_zone() == Some(zone) || volume.availability_zone_id() == Some(zone))
                            .then_some(())
                            .ok_or_else(|| sdk(Provider::Aws, "locate the EBS volume")("the observed volume is in another Availability Zone"))?;
                        disk(&volume)
                    },
                )
                .await,
        Object::Snapshot { disk } =>
            lookup
                .observe(
                    async |id| storage::find_snapshot(client, id).await,
                    async |attempt| storage::recover_snapshot(client, disk.map(|source| source.id.as_str()), attempt).await,
                    |native| snapshot(&native),
                )
                .await,
        Object::Address => lookup.observe(async |id| addresses::find(client, id).await, async |attempt| addresses::recover(client, attempt).await, |native| address(&native)).await,
        Object::Image { .. } => lookup.observe(async |id| storage::find_image(client, id).await, async |attempt| storage::recover_image(client, attempt).await, |native| image(&native)).await,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ec2AssetReceipt {
    id: String,
    request: Option<String>,
    effect: Effect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Effect {
    Ready { kind: Kind, owner: Uuid },
    Adopt(Uuid),
    Grow(i32),
    Attach { instance: String, device: String },
    Detach(String),
    Associate(String),
    Disassociate,
    Retire(Kind),
}

impl Ec2AssetReceipt {
    fn record(id: &str, request: Option<&str>, effect: Effect) -> Receipt {
        Receipt { id: Some(id.to_owned()), native: Some(lifecycle::Receipt::AwsAsset(Self { id: id.to_owned(), request: request.map(str::to_owned), effect })) }
    }
}

pub(in crate::compute) async fn change(client: &Client, spec: &Ec2, change: Change<'_>, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let provider = Provider::Aws;
    let rejected = |reason| sdk(provider, "interpret the EC2 storage request")(reason);
    let created = |id: Option<&str>, request: Option<&str>, kind| {
        id.map(|id| Ec2AssetReceipt::record(id, request, Effect::Ready { kind, owner: attempt }))
            .ok_or_else(|| sdk(provider, "read the EC2 asset receipt")("the provider omitted the asset ID").unconfirmed())
    };
    match change {
        Change::CreateDisk { size, snapshot } => {
            let zone = spec.zone.as_deref().ok_or_else(|| rejected("an EBS volume needs an explicit Availability Zone"))?;
            let snapshot =
                snapshot.map(|source| (source.id == source.immutable).then_some(source.id.as_str()).ok_or_else(|| rejected("the snapshot differs from its recorded identity"))).transpose()?;
            let native = storage::volume(client, zone, gibibytes(provider, size)?, snapshot, None, attempt).await?;
            created(native.volume_id(), native.request_id(), Kind::Disk)
        }
        Change::AdoptDisk { disk } => {
            (disk.id == disk.immutable).then_some(()).ok_or_else(|| rejected("the EBS volume differs from its recorded identity"))?;
            let request = storage::adopt(client, &disk.id, attempt).await?;
            Ok(Ec2AssetReceipt::record(&disk.id, request.as_deref(), Effect::Adopt(attempt)))
        }
        Change::GrowDisk { disk, size, owner } => {
            let volume = disk_for_change(client, disk, owner).await?;
            let size = gibibytes(provider, size)?;
            let target = i32::try_from(size.get()).map_err(sdk(provider, "represent the EBS volume size in GiB"))?;
            let native = storage::grow(client, &volume, size).await?;
            Ok(Ec2AssetReceipt::record(&disk.id, native.as_ref().and_then(RequestId::request_id), Effect::Grow(target)))
        }
        Change::AttachDisk { disk, machine, slot, owner } => {
            let (current_result, volume_result) = futures::join!(asset_machine(client, spec, machine), disk_for_change(client, disk, owner));
            let current = current_result?;
            let volume = volume_result?;
            let device = match slot {
                Some(DiskSlot::Device(device)) => device.clone(),
                Some(DiskSlot::Lun(_)) => return Err(rejected("EBS attachments use a device name")),
                None => disk_device(machine.id, &current, &volume)?,
            };
            let native = storage::attach(client, machine.id, &current, &volume, &device).await?;
            Ok(Ec2AssetReceipt::record(&disk.id, native.as_ref().and_then(RequestId::request_id), Effect::Attach { instance: machine.id.to_owned(), device }))
        }
        Change::DetachDisk { disk, machine, interface, owner } => {
            let (current_result, prerequisite) = futures::join!(asset_machine(client, spec, machine), disk_for_change(client, disk, owner));
            let current = current_result?;
            prerequisite?;
            let mismatch = interface.is_some_and(|expected| {
                current
                    .block_device_mappings()
                    .iter()
                    .find(|mapping| mapping.ebs().and_then(|ebs| ebs.volume_id()) == Some(disk.id.as_str()))
                    .and_then(|mapping| mapping.device_name())
                    .is_some_and(|actual| actual != expected)
            });
            (!mismatch).then_some(()).ok_or_else(|| rejected("the EBS volume is attached at a different device"))?;
            let native = storage::detach(client, machine.id, &current, &disk.id).await?;
            Ok(Ec2AssetReceipt::record(&disk.id, native.as_ref().and_then(RequestId::request_id), Effect::Detach(machine.id.to_owned())))
        }
        Change::CaptureSnapshot { disk, owner } => {
            disk_for_change(client, disk, owner).await?;
            let native = storage::snapshot(client, &disk.id, attempt).await?;
            created(native.snapshot_id(), native.request_id(), Kind::Snapshot)
        }
        Change::ReserveAddress { family: AddressFamily::Ipv4 } => {
            let native = addresses::reserve(client, attempt).await?;
            created(native.allocation_id(), native.request_id(), Kind::Address)
        }
        Change::ReserveAddress { family: AddressFamily::Ipv6 } => Err(rejected("Elastic IP allocation supplies IPv4")),
        Change::AssignAddress { address, machine, interface, .. } | Change::UnassignAddress { address, machine, interface } => {
            (address.id == address.immutable).then_some(()).ok_or_else(|| rejected("the Elastic IP differs from its recorded identity"))?;
            let current = asset_machine(client, spec, machine).await?;
            let interface = nic(&current, machine.id, interface)?;
            let (request, effect) = match change {
                Change::AssignAddress { .. } => {
                    let native = addresses::associate(client, &address.id, &interface).await?;
                    (native.as_ref().and_then(RequestId::request_id).map(str::to_owned), Effect::Associate(interface))
                }
                _ => (addresses::disassociate(client, &address.id, &interface).await?, Effect::Disassociate),
            };
            Ok(Ec2AssetReceipt::record(&address.id, request.as_deref(), effect))
        }
        Change::CaptureImage { machine } => {
            let current = asset_machine(client, spec, machine).await?;
            let native = storage::image(client, machine.id, &current, attempt).await?;
            created(native.image_id(), native.request_id(), Kind::Image)
        }
    }
}

fn disk_device(instance: &str, current: &Instance, volume: &Volume) -> Result<String, VendorsError> {
    let present = volume
        .attachments()
        .iter()
        .find(|attached| attached.instance_id() == Some(instance) && matches!(attached.state(), Some(VolumeAttachmentState::Attached | VolumeAttachmentState::Attaching)))
        .and_then(|attached| attached.device());
    match present {
        Some(device) => Ok(device.to_owned()),
        None => {
            let used = current.block_device_mappings().iter().filter_map(|mapping| mapping.device_name());
            let reserved = used.filter_map(|device| device.strip_prefix("/dev/sd").or_else(|| device.strip_prefix("/dev/xvd"))).collect::<std::collections::BTreeSet<_>>();
            ('f'..='p')
                .map(|letter| letter.to_string())
                .find(|name| !reserved.contains(name.as_str()))
                .map(|name| format!("/dev/sd{name}"))
                .ok_or_else(|| sdk(Provider::Aws, "choose an EBS attachment device")(format!("{instance} has no free EBS data device")))
        }
    }
}

async fn asset_machine(client: &Client, spec: &Ec2, target: OwnedInstance<'_>) -> Result<Instance, VendorsError> {
    let error = sdk(Provider::Aws, "identify the EC2 instance for the asset change");
    let () = (target.id == target.immutable_id).then_some(()).ok_or_else(|| error("the instance no longer matches the recorded ID".to_owned()))?;
    let found = existing(client, target.id).await?;
    location(spec, &found)?;
    let owner = target.allocation.map(|id| id.to_string());
    (super::owner(&found).and_then(aws_sdk_ec2::types::Tag::value) == owner.as_deref()).then_some(found).ok_or_else(|| error(format!("{} no longer has the recorded allocation", target.id)))
}

async fn disk_for_change(client: &Client, identity: &Identity, owner: Option<Uuid>) -> Result<Volume, VendorsError> {
    let error = sdk(Provider::Aws, "resolve the recorded EBS volume");
    (identity.id == identity.immutable).then_some(()).ok_or_else(|| error(format!("{} differs from its recorded identity", identity.id)))?;
    let found = storage::find_volume(client, &identity.id).await?.ok_or_else(|| error(format!("{} is absent", identity.id)))?;
    let expected = owner.map(|owner| owner.to_string());
    (expected.as_deref() == storage::volume_owner(&found)).then_some(found).ok_or_else(|| error(format!("{} has different ownership", identity.id)))
}

fn nic(current: &Instance, instance: &str, requested: Option<&str>) -> Result<String, VendorsError> {
    let mut interfaces = current.network_interfaces().iter().filter(|interface| {
        requested.map_or_else(
            || interface.attachment().is_some_and(|attachment| attachment.device_index() == Some(0) && attachment.network_card_index().unwrap_or(0) == 0),
            |id| interface.network_interface_id() == Some(id),
        )
    });
    let first = interfaces.next().and_then(|interface| interface.network_interface_id());
    first.filter(|_| interfaces.next().is_none()).map(str::to_owned).ok_or_else(|| sdk(Provider::Aws, "identify the EC2 network interface")(instance.to_owned()))
}

fn disk(volume: &Volume) -> Result<Resource, VendorsError> {
    let missing = sdk(Provider::Aws, "observe EBS disk identity and size");
    let id = volume.volume_id().ok_or_else(|| missing("the provider omitted the volume ID"))?;
    let gib = volume.size().and_then(|gib| u64::try_from(gib).ok()).ok_or_else(|| missing("the provider omitted the disk size"))?;
    let attached = volume
        .attachments()
        .iter()
        .filter(|attachment| attachment.state() != Some(&VolumeAttachmentState::Detached))
        .map(|attached| {
            let machine = attached.instance_id().or_else(|| attached.associated_resource()).map(str::to_owned).ok_or_else(|| missing("the provider omitted the attached instance"))?;
            Ok::<_, VendorsError>(Attachment { machine, interface: attached.device().map(str::to_owned) })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let ready = matches!(volume.state(), Some(VolumeState::Available | VolumeState::InUse))
        && volume.attachments().iter().all(|attachment| matches!(attachment.state(), Some(VolumeAttachmentState::Attached | VolumeAttachmentState::Detached)));
    let mut observed = resource(id, id, ready, Details::Disk { bytes: Some(bytesize::ByteSize::gib(gib).as_u64()), attached });
    observed.owner = storage::volume_owner(volume).and_then(|value| value.parse().ok());
    Ok(observed)
}

fn snapshot(native: &Snapshot) -> Result<Resource, VendorsError> {
    let id = native.snapshot_id().ok_or_else(|| sdk(Provider::Aws, "observe EBS snapshot identity")("the provider omitted the snapshot ID"))?;
    Ok(resource(id, id, native.state() == Some(&SnapshotState::Completed), Details::Snapshot).owned(tagged(native.tags())))
}

fn image(native: &Image) -> Result<Resource, VendorsError> {
    let id = native.image_id().ok_or_else(|| sdk(Provider::Aws, "observe EC2 image identity")("the provider omitted the image ID"))?;
    Ok(resource(id, id, native.state() == Some(&ImageState::Available), Details::Image).owned(tagged(native.tags())))
}

fn address(native: &Address) -> Result<Resource, VendorsError> {
    let id = native.allocation_id().ok_or_else(|| sdk(Provider::Aws, "observe Elastic IP identity")("the provider omitted the allocation ID"))?;
    let ip = native.public_ip().map(str::parse).transpose().map_err(sdk(Provider::Aws, "decode the Elastic IP"))?;
    let assigned = native.network_interface_id().map(|interface| Attachment { machine: native.instance_id().unwrap_or(interface).to_owned(), interface: Some(interface.to_owned()) });
    Ok(resource(id, id, ip.is_some(), Details::Address { ip, assigned: assigned.into_iter().collect() }).owned(tagged(native.tags())))
}

fn tagged(tags: &[aws_sdk_ec2::types::Tag]) -> Option<Uuid> { tags.iter().find_map(|tag| (tag.key() == Some(ALLOCATION_LABEL)).then(|| tag.value()?.parse().ok()).flatten()) }

pub(in crate::compute) async fn retire(client: &Client, kind: Kind, identity: &Identity) -> Result<Receipt, VendorsError> {
    let id = identity.id.as_str();
    let request = match kind {
        Kind::Disk => client.delete_volume().volume_id(id).send().await.map_err(aws_mutation("delete the EBS volume"))?.request_id().map(str::to_owned),
        Kind::Snapshot => client.delete_snapshot().snapshot_id(id).send().await.map_err(aws_mutation("delete the EBS snapshot"))?.request_id().map(str::to_owned),
        Kind::Image => client.deregister_image().image_id(id).delete_associated_snapshots(false).send().await.map_err(aws_mutation("deregister the EC2 image"))?.request_id().map(str::to_owned),
        Kind::Address => client.release_address().allocation_id(id).send().await.map_err(aws_mutation("release the Elastic IP"))?.request_id().map(str::to_owned),
    };
    Ok(Ec2AssetReceipt::record(id, request.as_deref(), Effect::Retire(kind)))
}

async fn retired(client: &Client, kind: Kind, id: &str) -> Result<bool, VendorsError> {
    match kind {
        Kind::Disk => storage::find_volume(client, id).await.map(|found| found.is_none_or(|volume| volume.state() == Some(&VolumeState::Deleted))),
        Kind::Snapshot => storage::find_snapshot(client, id).await.map(|found| found.is_none()),
        Kind::Image => storage::find_image(client, id).await.map(|found| found.is_none_or(|image| image.state() == Some(&ImageState::Deregistered))),
        Kind::Address => addresses::find(client, id).await.map(|found| found.is_none()),
    }
}

fn terminal_volume(volume: &Volume, id: &str) -> Option<String> {
    match volume.state() {
        Some(state @ (VolumeState::Error | VolumeState::Deleting | VolumeState::Deleted)) => Some(format!("the EBS volume {id} is in state {}", state.as_str())),
        _ => None,
    }
}

async fn live_volume(client: &Client, id: &str) -> Result<Volume, VendorsError> {
    let failed = |detail| sdk(Provider::Aws, "observe the EC2 asset operation")(detail);
    let volume = storage::find_volume(client, id).await?.ok_or_else(|| failed(format!("{id} is absent")))?;
    terminal_volume(&volume, id).map_or(Ok(volume), |reason| Err(failed(reason)))
}

pub(in crate::compute) async fn applied(client: &Client, receipt: &Ec2AssetReceipt) -> Result<bool, VendorsError> {
    let id = receipt.id.as_str();
    let failed = |detail| sdk(Provider::Aws, "observe the EC2 asset operation")(detail);
    match &receipt.effect {
        Effect::Retire(kind) => retired(client, *kind, id).await,
        Effect::Ready { kind, owner } => {
            let observed = match kind {
                Kind::Disk => storage::find_volume(client, id).await?.map(|native| disk(&native).map(|resource| (resource, terminal_volume(&native, id)))),
                Kind::Snapshot => storage::find_snapshot(client, id).await?.map(|native| {
                    let terminal = (native.state() == Some(&SnapshotState::Error)).then(|| format!("the snapshot {id} failed"));
                    snapshot(&native).map(|resource| (resource, terminal))
                }),
                Kind::Image => storage::find_image(client, id).await?.map(|native| {
                    let terminal = match native.state() {
                        Some(state @ (ImageState::Error | ImageState::Failed | ImageState::Invalid | ImageState::Disabled | ImageState::Deregistered)) => {
                            Some(format!("the machine image {id} is in state {}", state.as_str()))
                        }
                        _ => None,
                    };
                    image(&native).map(|resource| (resource, terminal))
                }),
                Kind::Address => addresses::find(client, id).await?.map(|native| address(&native).map(|resource| (resource, None))),
            }
            .transpose()?;
            match observed {
                Some((found, _)) if found.owner.is_some() && found.owner != Some(*owner) => Err(failed(format!("{id} does not belong to {owner}"))),
                Some((_, Some(reason))) => Err(failed(reason)),
                Some((found, None)) if found.owner == Some(*owner) => Ok(found.ready),
                _ => Ok(false),
            }
        }
        Effect::Adopt(owner) => {
            let volume = live_volume(client, id).await?;
            let expected = owner.to_string();
            match storage::volume_owner(&volume) {
                Some(actual) if actual == expected => Ok(true),
                Some(_) => Err(failed(format!("{id} does not belong to {owner}"))),
                None => Ok(false),
            }
        }
        Effect::Grow(size) => {
            let modifications = match client.describe_volumes_modifications().volume_ids(id).send().await {
                Err(error) if error.as_service_error().and_then(aws_sdk_ec2::error::ProvideErrorMetadata::code) == Some("InvalidVolumeModification.NotFound") => None,
                result => Some(result.map_err(aws_error("observe the EBS volume modification"))?),
            };
            let status = modifications
                .as_ref()
                .and_then(|output| output.volumes_modifications().iter().find(|modification| modification.volume_id() == Some(id) && modification.target_size() == Some(*size)));
            match status.and_then(|modification| modification.modification_state()) {
                Some(VolumeModificationState::Failed) => Err(failed(format!("the EBS volume resize {id} failed: {}", status.and_then(|value| value.status_message()).unwrap_or_default()))),
                Some(VolumeModificationState::Modifying) => Ok(false),
                _ => Ok(live_volume(client, id).await?.size().is_some_and(|actual| actual >= *size)),
            }
        }
        Effect::Attach { instance, device } => {
            let volume = live_volume(client, id).await?;
            match volume.attachments().iter().find(|attachment| attachment.instance_id() == Some(instance) && attachment.state() != Some(&VolumeAttachmentState::Detached)) {
                Some(attachment) if attachment.device() != Some(device) => Err(failed(format!("{id} is attached to {instance} at {}, expected {device}", attachment.device().unwrap_or("unknown")))),
                Some(attachment) => Ok(attachment.state() == Some(&VolumeAttachmentState::Attached)),
                None => Ok(false),
            }
        }
        Effect::Detach(instance) => Ok(live_volume(client, id)
            .await?
            .attachments()
            .iter()
            .all(|attachment| attachment.instance_id() != Some(instance) || attachment.state() == Some(&VolumeAttachmentState::Detached))),
        Effect::Associate(interface) => match addresses::find(client, id).await? {
            None => Err(failed(format!("{id} is absent"))),
            Some(address) => match (address.network_interface_id(), address.association_id()) {
                (Some(actual), association) if actual == interface.as_str() => Ok(association.is_some()),
                (Some(actual), _) => Err(failed(format!("{id} is associated with {actual}, expected {interface}"))),
                (None, _) => Ok(false),
            },
        },
        Effect::Disassociate => match addresses::find(client, id).await? {
            None => Err(failed(format!("{id} is absent"))),
            Some(address) => Ok(address.association_id().is_none() && address.network_interface_id().is_none()),
        },
    }
}
