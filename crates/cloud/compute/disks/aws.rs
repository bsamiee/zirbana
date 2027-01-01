use core::{future::ready, num::NonZero, pin::pin};

use aws_sdk_ec2::Client;
use aws_sdk_ec2::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_ec2::operation::attach_volume::AttachVolumeError;
use aws_sdk_ec2::types::{self, ImageState, ResourceType, SnapshotState, StateReason, VolumeAttachmentState, VolumeModification, VolumeModificationState, VolumeState};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::{StreamExt, stream};
use itertools::iproduct;
use uuid::Uuid;
use zirbana_accounts::aws::ec2::{Regional, made, owner_tags};
use zirbana_accounts::aws::{Account, PROVIDER, write_error};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Observation, Operation, Owner, ProviderError, Refusal, Scope, Status, Submission};

use super::{Change, Disk, Image, ImageRequest, Snapshot, bytes};
use crate::attachments::Change::{Attach, Detach};
use crate::attachments::{Attachment, GuestDevice, Placement};
use crate::hardware::{DiskKind, architecture, aws::root_bytes};
use crate::machines::aws::{TOKEN, performance};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISKS]

impl Kind<Account> for Disk {
    type Native = Regional<types::Volume>;

    fn guarantees() -> Guarantees { Guarantees { idempotency: TOKEN, .. } }

    fn observe(_: &Account, native: Regional<types::Volume>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let current = native.attachments().iter().filter(|attachment| attachment.state() != Some(&VolumeAttachmentState::Detached));
        let is_settled = current.clone().all(|attachment| attachment.state() == Some(&VolumeAttachmentState::Attached));
        let volume = native.volume_id().unwrap_or("an EBS attachment");
        let attached = current
            .map(|attachment| {
                let machine = attachment.instance_id().or_else(|| attachment.associated_resource()).ok_or_else(|| ProviderError::incomplete(PROVIDER, volume))?;
                let slot = attachment.device().and_then(|device| device.strip_prefix("/dev/sd").or_else(|| device.strip_prefix("/dev/xvd")));
                let links = slot.into_iter().flat_map(|slot| ["/dev/xvd", "/dev/sd"].map(|prefix| format!("{prefix}{slot}").into())).collect();
                let device = GuestDevice { links, serials: vec![volume.replace('-', ""), volume.to_owned()] };
                Ok(Attachment { machine: machine.to_owned(), interface: attachment.device().map(str::to_owned), device: Some(device), .. })
            })
            .collect::<Result<_, ProviderError>>()?;
        let count = |value: Option<i32>| value?.try_into().ok().and_then(NonZero::new);
        let kind = native.volume_type().map(|kind| DiskKind { name: kind.as_str().to_owned(), iops: count(native.iops()), throughput: count(native.throughput()) });
        let condition = match native.state() {
            Some(VolumeState::Available | VolumeState::InUse) => is_settled.into(),
            Some(VolumeState::Error) => Condition::Failed("the EBS volume failed".to_owned()),
            Some(VolumeState::Deleting | VolumeState::Deleted) => Condition::Leaving,
            _ => Condition::Pending,
        };
        native.observation(condition, Self { bytes: bytes(native.size()), kind, attached, .. })
    }

    async fn create(account: &Account, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let ((kind, iops, throughput), zone) = (performance(request.kind), account.zone_name(None).await?);
        let call = account
            .writer(account.location())
            .create_volume()
            .set_availability_zone(zone)
            .size(PROVIDER.gibibytes(request.bytes)?)
            .volume_type(kind)
            .set_iops(iops)
            .set_throughput(throughput)
            .set_snapshot_id(request.snapshot.map(|source| source.identity.id.clone()))
            .encrypted(true)
            .client_token(owner)
            .tag_specifications(owner_tags(ResourceType::Volume, owner));
        made(call.send().await.map_err(write_error)?.volume_id, owner)
    }

    async fn apply(account: &Account, disk: &Observation<Self>, change: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let (id, client) = (&disk.identity.id, account.writer(&disk.location));
        match change {
            Change::Grow(bytes) => grow(&client, id, PROVIDER.gibibytes(*bytes)?).await,
            Change::Attachment(Attach { to, .. }) => attach(&client, id, to).await,
            Change::Attachment(Detach { from, halted }) => client.detach_volume().instance_id(&from.machine).volume_id(id).force(halted.is_some()).send().await.map(drop).map_err(write_error),
        }
        .map(Operation::from)
    }
}

async fn grow(client: &Client, id: &str, size: i32) -> Result<(), ProviderError> {
    match client.modify_volume().volume_id(id).size(size).send().await.map(drop).map_err(write_error) {
        Err(refused) if refused.status() == Status::Conflict => {
            let latest = client.describe_volumes_modifications().volume_ids(id).send().await;
            let reaches = |growth: &VolumeModification| {
                matches!(growth.modification_state(), Some(VolumeModificationState::Modifying | VolumeModificationState::Optimizing)) && growth.target_size() >= Some(size)
            };
            latest.is_ok_and(|latest| latest.volumes_modifications().iter().any(reaches)).ok_or(refused)
        }
        sent => sent,
    }
}

async fn attach(client: &Client, id: &str, place: &Placement<'_>) -> Result<(), ProviderError> {
    let instance = &place.machine.identity.id;
    let is_free = |name: &&String| !place.machine.observed.disks.iter().filter_map(|disk| disk.interface.as_deref()).any(|taken| name.ends_with(taken));
    let names = iproduct!('a'..='d', 'a'..='z').map(|(series, letter)| format!("/dev/xvd{series}{letter}")).filter(|name| name.as_str() <= "/dev/xvddx").collect::<Vec<_>>();
    let first = id.bytes().map(usize::from).sum::<usize>();
    let free = || names.iter().cycle().skip(first).take(names.len()).filter(is_free).cloned().collect();
    let devices = place.interface.map_or_else(free, |name| vec![name.to_owned()]);
    let is_taken = |refused: &SdkError<AttachVolumeError>| refused.code() == Some("InvalidParameterValue") && refused.message().is_some_and(|reason| reason.contains("already in use"));
    let sends = stream::iter(devices).then(|device| client.attach_volume().instance_id(instance).volume_id(id).device(device).send());
    let sent = pin!(sends.skip_while(|sent| ready(sent.as_ref().is_err_and(is_taken)))).next().await;
    let sent = sent.ok_or_else(|| PROVIDER.refuse(instance, Refusal::State("every device name open to the disk is in use")))?;
    sent.map(drop).map_err(write_error)
}

// --- [SNAPSHOTS]

impl Kind<Account> for Snapshot {
    type Native = Regional<types::Snapshot>;

    fn observe(_: &Account, native: Regional<types::Snapshot>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let source = native.volume_id().filter(|_| native.transfer_type().is_none()).map(str::to_owned);
        let kind = native.storage_tier().map(|tier| tier.as_str().to_owned());
        let condition = match native.state() {
            Some(SnapshotState::Completed) => Condition::Ready,
            Some(SnapshotState::Error) => Condition::Failed(native.state_message().unwrap_or("the EBS snapshot failed").to_owned()),
            _ => Condition::Pending,
        };
        native.observation(condition, Self { bytes: bytes(native.volume_size()), kind, source, created_at: native.start_time().and_then(|at| at.to_jiff().ok()) })
    }

    async fn create(account: &Account, disk: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let call = account.writer(&disk.location).create_snapshot().volume_id(&disk.identity.id).tag_specifications(owner_tags(ResourceType::Snapshot, owner));
        made(call.send().await.map_err(write_error)?.snapshot_id, owner)
    }
}

// --- [IMAGES]

impl Kind<Account> for Image {
    type Native = Regional<types::Image>;

    fn guarantees() -> Guarantees { Guarantees { idempotency: Idempotency::Name, .. } }

    fn observe(_: &Account, native: Regional<types::Image>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let condition = match native.state() {
            Some(ImageState::Available) => Condition::Ready,
            Some(ImageState::Error | ImageState::Failed | ImageState::Invalid) =>
                Condition::Failed(native.state_reason().and_then(StateReason::message).unwrap_or("capturing the EC2 image failed").to_owned()),
            _ => Condition::Pending,
        };
        let observed = Self {
            architecture: native.architecture().map(|arch| architecture(arch.as_str())),
            minimum_disk_bytes: root_bytes(&native),
            created_at: native.creation_date().and_then(|date| date.parse().ok()),
        };
        Ok(Observation { name: native.name().map(str::to_owned), ..native.observation(condition, observed)? })
    }

    async fn create(account: &Account, ImageRequest { machine, .. }: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let tags = [ResourceType::Image, ResourceType::Snapshot].map(|kind| owner_tags(kind, owner)).to_vec();
        let call = account.writer(&machine.location).create_image().instance_id(&machine.identity.id).name(Owner::name("image", owner)).no_reboot(true).set_tag_specifications(Some(tags));
        made(call.send().await.map_err(write_error)?.image_id, owner)
    }
}
