use core::future::ready;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{self, BlockDeviceMapping, ImageState, ResourceType, StateReason};
use aws_smithy_types_convert::stream::PaginationStreamExt;
use bytesize::ByteSize;
use futures::{StreamExt, TryStreamExt};
use uuid::Uuid;
use zirbana_accounts::aws::{Account, read_error, write_error};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, ProviderError, Refusal, Replay, Submission, Supplier};

use super::Image;
use crate::hardware::architecture;
use crate::machines::aws::{PROVIDER, mark, marked, once, owner_tags, selection};
use crate::machines::{Machine, PowerState};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Image> for Account {
    fn list(&self) -> Discovery<'_, Image> { images(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Image>>, ProviderError> { lookup.select(PROVIDER, images(self, Some(lookup))).await }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        (machine.observed.power == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("an image is captured from a stopped instance")))?;
        let tags = [ResourceType::Image, ResourceType::Snapshot].map(|kind| owner_tags(kind, owner)).to_vec();
        let request = Client::new(&self.at(&machine.location)).create_image().instance_id(id).name(Lookup::Owner(owner).name("image")).no_reboot(true).set_tag_specifications(Some(tags));
        let created = request.customize().config_override(once()).send().await.map_err(write_error("capture the EC2 image"))?;
        created.image_id().map(|image| Submission::new(image, None)).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the captured EC2 image").unconfirmed())
    }

    async fn mark(&self, found: &Observation<Image>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { mark(self, found, owner).await }

    async fn delete(&self, found: &Observation<Image>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let request = Client::new(&self.at(&found.location)).deregister_image().image_id(&found.identity.id).delete_associated_snapshots(false);
        request.send().await.map(|_| None).map_err(write_error("deregister the EC2 image"))
    }
}

fn images<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Image> {
    let owners = (!matches!(lookup, Some(Lookup::Id(_)))).then(|| vec!["self".to_owned()]);
    let filter = lookup.map(|lookup| vec![selection("image-id", lookup)]);
    account.discover(move |config| {
        let rows = Client::new(&config).describe_images().set_owners(owners.clone()).include_disabled(true).set_filters(filter.clone()).into_paginator().items().send().into_stream_03x();
        rows.map_err(read_error("list the EC2 images")).try_filter(|image| ready(image.state() != Some(&ImageState::Deregistered))).map(|image| describe(&image?))
    })
}

fn describe(native: &types::Image) -> Result<Observation<Image>, ProviderError> {
    let id = native.image_id().ok_or_else(|| ProviderError::incomplete(PROVIDER, "an EC2 image"))?;
    let root = native.block_device_mappings().iter().find(|mapping| mapping.device_name() == native.root_device_name()).and_then(BlockDeviceMapping::ebs);
    let is_failed = matches!(native.state(), Some(ImageState::Error | ImageState::Failed | ImageState::Invalid));
    let observed = Image {
        architecture: native.architecture().map(|arch| architecture(arch.as_str())),
        minimum_disk_bytes: root.and_then(|disk| disk.volume_size()?.try_into().ok()).map(|size| ByteSize::gib(size).as_u64()),
        created_at: native.creation_date().and_then(|date| date.parse().ok()),
    };
    Ok(Observation {
        name: native.name().map(str::to_owned),
        failure: is_failed.then(|| native.state_reason().and_then(StateReason::message).unwrap_or("capturing the EC2 image failed").to_owned()),
        ..Observation::new(id, id, marked(native.tags()), native.state() == Some(&ImageState::Available), observed)
    })
}
