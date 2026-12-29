use core::{future::ready, num::NonZero, pin::pin};

use async_trait::async_trait;
use aws_sdk_ec2::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_ec2::operation::attach_volume::AttachVolumeError;
use aws_sdk_ec2::types::{
    self, BlockDeviceMapping, EbsBlockDevice, ImageState, ResourceType, SnapshotState, StateReason, VolumeAttachmentState, VolumeModification, VolumeModificationState, VolumeState,
};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::{StreamExt, stream};
use itertools::iproduct;
use reqwest::StatusCode;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{Regional, made, owner_tags};
use zirbana_accounts::{Kind, Location, Observation, Operation, Owner, ProviderError, Refusal, Replay, Scope, Submission};

use super::{Attachment, Change, Disk, DiskKind, GuestDevice, Image, Request, Snapshot, bytes, require_stopped_machine};
use crate::machines::aws::{PROVIDER, TOKEN, performance, zone};
use crate::{hardware::architecture, machines::Machine};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Account> for Disk {
    type Native = Regional<types::Volume>;

    const ENDPOINT: &'static str = "volume-id";
    const REPLAY: Replay = TOKEN;

    async fn observe(account: &Account, native: Regional<types::Volume>) -> Result<Observation<Self>, ProviderError> {
        let held = native.attachments().iter().filter(|held| held.state() != Some(&VolumeAttachmentState::Detached));
        let is_settled = held.clone().all(|held| held.state() == Some(&VolumeAttachmentState::Attached));
        let volume = native.volume_id().unwrap_or("an EBS attachment");
        let attached = held
            .map(|held| {
                let machine = held.instance_id().or_else(|| held.associated_resource()).ok_or_else(|| ProviderError::incomplete(PROVIDER, volume))?;
                let slot = held.device().and_then(|device| device.strip_prefix("/dev/sd").or_else(|| device.strip_prefix("/dev/xvd")));
                let links = slot.into_iter().flat_map(|slot| ["/dev/xvd", "/dev/sd"].map(|prefix| format!("{prefix}{slot}").into())).collect();
                let device = GuestDevice { links, serials: vec![volume.replace('-', ""), volume.to_owned()] };
                Ok(Attachment { machine: machine.to_owned(), interface: held.device().map(str::to_owned), device: Some(device) })
            })
            .collect::<Result<_, ProviderError>>()?;
        let count = |value: Option<i32>| value?.try_into().ok().and_then(NonZero::new);
        let kind = native.volume_type().map(|kind| DiskKind { name: kind.as_str().to_owned(), iops: count(native.iops()), throughput: count(native.throughput()) });
        let ready = is_settled && matches!(native.state(), Some(VolumeState::Available | VolumeState::InUse));
        let observed = native.observation(ready, Self { bytes: bytes(native.size()), kind, attached, .. })?;
        Ok(Observation {
            location: Location { zone: account.zone([native.availability_zone_id(), native.availability_zone()]), ..observed.location },
            failure: (native.state() == Some(&VolumeState::Error)).then(|| "the EBS volume failed".to_owned()),
            ..observed
        })
    }

    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let snapshot = request.source(account).await?;
        let ((kind, iops, throughput), (zone, zone_id)) = (performance(request.kind), zone(account));
        let call = account
            .writer(account.location())
            .create_volume()
            .set_availability_zone(zone)
            .set_availability_zone_id(zone_id)
            .size(PROVIDER.gibibytes(request.bytes)?)
            .volume_type(kind)
            .set_iops(iops)
            .set_throughput(throughput)
            .set_snapshot_id(snapshot.map(|source| source.id))
            .encrypted(true)
            .client_token(owner)
            .tag_specifications(owner_tags(ResourceType::Volume, owner));
        made(call.send().await.map_err(write_error("create the EBS volume"))?.volume_id, owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, client) = (&found.identity.id, account.writer(&found.location));
        match change {
            Change::Grow(bytes) => {
                let size = PROVIDER.gibibytes(*bytes)?;
                match client.modify_volume().volume_id(id).size(size).send().await.map(drop).map_err(write_error("grow the EBS volume")) {
                    Err(refused) if refused.status() == Some(StatusCode::CONFLICT) => {
                        let latest = client.describe_volumes_modifications().volume_ids(id).send().await;
                        let reaches = |held: &VolumeModification| {
                            matches!(held.modification_state(), Some(VolumeModificationState::Modifying | VolumeModificationState::Optimizing)) && held.target_size() >= Some(size)
                        };
                        latest.is_ok_and(|latest| latest.volumes_modifications().iter().any(reaches)).ok_or(refused)
                    }
                    sent => sent,
                }
            }
            Change::Attach(place) => {
                let instance = &place.machine.identity.id;
                let is_free = |name: &&String| !place.machine.observed.disks.iter().filter_map(|disk| disk.interface.as_deref()).any(|held| name.ends_with(held));
                let names = iproduct!('a'..='d', 'a'..='z').map(|(series, letter)| format!("/dev/xvd{series}{letter}")).filter(|name| name.as_str() <= "/dev/xvddx").collect::<Vec<_>>();
                let first = id.bytes().map(usize::from).sum::<usize>();
                let free = || names.iter().cycle().skip(first).take(names.len()).filter(is_free).cloned().collect();
                let devices = place.interface.map_or_else(free, |name| vec![name.to_owned()]);
                let is_taken = |refused: &SdkError<AttachVolumeError>| refused.code() == Some("InvalidParameterValue") && refused.message().is_some_and(|reason| reason.contains("already in use"));
                let sends = stream::iter(devices).then(|device| client.attach_volume().instance_id(instance).volume_id(id).device(device).send());
                let sent = pin!(sends.skip_while(|sent| ready(sent.as_ref().is_err_and(is_taken)))).next().await;
                let sent = sent.ok_or_else(|| PROVIDER.refuse(instance, Refusal::State("every device name open to the disk is in use")))?;
                sent.map(drop).map_err(write_error("attach the EBS volume"))
            }
            Change::Detach(place) => client.detach_volume().instance_id(&place.machine.identity.id).volume_id(id).send().await.map(drop).map_err(write_error("detach the EBS volume")),
        }
        .map(|()| None)
    }
}

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Account> for Snapshot {
    type Native = Regional<types::Snapshot>;

    const ENDPOINT: &'static str = "snapshot-id";
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Account, native: Regional<types::Snapshot>) -> Result<Observation<Self>, ProviderError> {
        let source = native.volume_id().filter(|_| native.transfer_type().is_none()).map(str::to_owned);
        let observed = Self { bytes: bytes(native.volume_size()), source, created_at: native.start_time().and_then(|at| at.to_jiff().ok()) };
        Ok(Observation {
            failure: (native.state() == Some(&SnapshotState::Error)).then(|| native.state_message().unwrap_or("the EBS snapshot failed").to_owned()),
            ..native.observation(native.state() == Some(&SnapshotState::Completed), observed)?
        })
    }

    async fn create(account: &Account, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let call = account.writer(&disk.location).create_snapshot().volume_id(&disk.identity.id).tag_specifications(owner_tags(ResourceType::Snapshot, owner));
        made(call.send().await.map_err(write_error("start the EBS snapshot"))?.snapshot_id, owner)
    }
}

// --- [IMAGES]

#[async_trait]
impl Kind<Account> for Image {
    type Native = Regional<types::Image>;

    const ENDPOINT: &'static str = "image-id";

    async fn observe(_: &Account, native: Regional<types::Image>) -> Result<Observation<Self>, ProviderError> {
        let root = native.block_device_mappings().iter().find(|mapping| mapping.device_name() == native.root_device_name()).and_then(BlockDeviceMapping::ebs);
        let is_failed = matches!(native.state(), Some(ImageState::Error | ImageState::Failed | ImageState::Invalid));
        let observed = Self {
            architecture: native.architecture().map(|arch| architecture(arch.as_str())),
            minimum_disk_bytes: bytes(root.and_then(EbsBlockDevice::volume_size)),
            created_at: native.creation_date().and_then(|date| date.parse().ok()),
        };
        Ok(Observation {
            name: native.name().map(str::to_owned),
            failure: is_failed.then(|| native.state_reason().and_then(StateReason::message).unwrap_or("capturing the EC2 image failed").to_owned()),
            ..native.observation(native.state() == Some(&ImageState::Available), observed)?
        })
    }

    async fn create(account: &Account, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        require_stopped_machine(machine, PROVIDER)?;
        let tags = [ResourceType::Image, ResourceType::Snapshot].map(|kind| owner_tags(kind, owner)).to_vec();
        let call = account.writer(&machine.location).create_image().instance_id(&machine.identity.id).name(Owner::name("image", owner)).no_reboot(true).set_tag_specifications(Some(tags));
        made(call.send().await.map_err(write_error("capture the EC2 image"))?.image_id, owner)
    }
}
