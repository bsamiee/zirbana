use async_trait::async_trait;
use aws_sdk_ec2::types::{self, BlockDeviceMapping, EbsBlockDevice, ImageState, ResourceType, StateReason};
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{Regional, made, owner_tags};
use zirbana_accounts::{Kind, Observation, Owner, ProviderError, Submission};

use super::{Image, check_stopped};
use crate::disks::bytes;
use crate::hardware::architecture;
use crate::machines::Machine;
use crate::machines::aws::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        let id = &machine.identity.id;
        check_stopped(machine, PROVIDER)?;
        let tags = [ResourceType::Image, ResourceType::Snapshot].map(|kind| owner_tags(kind, owner)).to_vec();
        let call = account.writer(&machine.location).create_image().instance_id(id).name(Owner::name("image", owner)).no_reboot(true).set_tag_specifications(Some(tags));
        made(call.send().await.map_err(write_error("capture the EC2 image"))?.image_id, owner)
    }
}
