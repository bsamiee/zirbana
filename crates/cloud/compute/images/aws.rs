use core::future::ready;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{self, BlockDeviceMapping, EbsBlockDevice, Filter, ImageState, ResourceType, StateReason};
use futures::{StreamExt, TryStreamExt};
use uuid::Uuid;
use zirbana_accounts::aws::{Account, items, write_error};
use zirbana_accounts::ec2::{Kind, observation, once, owner_tags};
use zirbana_accounts::{Discovery, Lookup, Observation, ProviderError, Refusal};

use super::Image;
use crate::disks::bytes;
use crate::hardware::architecture;
use crate::machines::aws::PROVIDER;
use crate::machines::{Machine, PowerState};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind for Image {
    const FILTER: &'static str = "image-id";

    fn list(_: &Account, client: Client, filters: Option<Vec<Filter>>) -> Discovery<'_, Self> {
        let owners = filters.is_none().then(|| vec!["self".to_owned()]);
        let rows = items(client.describe_images().set_owners(owners).include_disabled(true).set_filters(filters).into_paginator().items().send(), "list the EC2 images");
        rows.try_filter(|image| ready(image.state() != Some(&ImageState::Deregistered))).map(|image| describe(&image?)).boxed()
    }

    async fn create(account: &Account, machine: &Observation<Machine>, owner: Uuid) -> Result<Option<String>, ProviderError> {
        let id = &machine.identity.id;
        (machine.observed.power == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("an image is captured from a stopped instance")))?;
        let tags = [ResourceType::Image, ResourceType::Snapshot].map(|kind| owner_tags(kind, owner)).to_vec();
        let call = account.client(&machine.location).create_image().instance_id(id).name(Lookup::Owner(owner).name("image")).no_reboot(true).set_tag_specifications(Some(tags));
        call.customize().config_override(once()).send().await.map(|created| created.image_id).map_err(write_error("capture the EC2 image"))
    }

    async fn delete(_: &Account, client: &Client, found: &Observation<Self>) -> Result<(), ProviderError> {
        client.deregister_image().image_id(&found.identity.id).delete_associated_snapshots(false).send().await.map(drop).map_err(write_error("deregister the EC2 image"))
    }
}

fn describe(native: &types::Image) -> Result<Observation<Image>, ProviderError> {
    let root = native.block_device_mappings().iter().find(|mapping| mapping.device_name() == native.root_device_name()).and_then(BlockDeviceMapping::ebs);
    let is_failed = matches!(native.state(), Some(ImageState::Error | ImageState::Failed | ImageState::Invalid));
    let observed = Image {
        architecture: native.architecture().map(|arch| architecture(arch.as_str())),
        minimum_disk_bytes: bytes(root.and_then(EbsBlockDevice::volume_size)),
        created_at: native.creation_date().and_then(|date| date.parse().ok()),
    };
    Ok(Observation {
        name: native.name().map(str::to_owned),
        failure: is_failed.then(|| native.state_reason().and_then(StateReason::message).unwrap_or("capturing the EC2 image failed").to_owned()),
        ..observation(native.image_id(), native.tags(), native.state() == Some(&ImageState::Available), observed)?
    })
}
