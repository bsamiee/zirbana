use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{DeviceType, Image, ImageState, InstanceStateName, ResourceType};
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Provider, ProviderError};

use crate::machines::MachineIdentity;
use crate::machines::aws::{Effect, Operation, Region, is_ready, own_account, owner_tags, selection, tagged_owner, unique, without_retry};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

impl Region {
    pub(crate) async fn read_image(&self, lookup: Lookup<'_>, _machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> {
        find(&self.client, lookup).await?.map(|image| describe(&image)).transpose()
    }

    pub(crate) async fn create_image(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let current = self.instance(machine).await?;
        (current.root_device_type() == Some(&DeviceType::Ebs) && current.state().and_then(|state| state.name()) == Some(&InstanceStateName::Stopped))
            .ok_or_else(|| ProviderError::sdk(Provider::Aws, "capture an EC2 machine image")(format!("{id} must be stopped with an EBS root device")))?;
        let created = self
            .client
            .create_image()
            .instance_id(id)
            .name(format!("image-{}", owner.simple()))
            .no_reboot(true)
            .tag_specifications(owner_tags(ResourceType::Image, owner))
            .tag_specifications(owner_tags(ResourceType::Snapshot, owner))
            .customize()
            .config_override(without_retry())
            .send()
            .await
            .map_err(write_error("capture the EC2 machine image"))?;
        created
            .image_id()
            .map(|image| Operation::submitted(image, Effect::Create(owner)))
            .ok_or_else(|| ProviderError::sdk(Provider::Aws, "read the EC2 image creation")("the provider omitted the image ID").unconfirmed())
    }

    pub(crate) async fn delete_image(&self, image: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.client.deregister_image().image_id(&image.id).delete_associated_snapshots(false).send().await.map_err(write_error("deregister the EC2 image"))?;
        Ok(Operation::submitted(&image.id, Effect::Delete))
    }

    pub(crate) async fn has_changed_image(&self, operation: &Operation) -> Result<bool, ProviderError> {
        let id = operation.id.as_str();
        let found = find(&self.client, Lookup::Id(id)).await?;
        let state = found.as_ref().and_then(Image::state);
        match (&operation.effect, &found, state) {
            (Effect::Delete, _, None | Some(ImageState::Deregistered)) => Ok(true),
            (Effect::Delete, ..) | (Effect::Create(_), None, _) => Ok(false),
            (Effect::Create(_), Some(_), Some(state @ (ImageState::Error | ImageState::Failed | ImageState::Invalid | ImageState::Disabled | ImageState::Deregistered))) =>
                Err(ProviderError::sdk(Provider::Aws, "observe the EC2 image creation")(format!("the machine image {id} is in state {}", state.as_str()))),
            (Effect::Create(owner), Some(image), _) => is_ready(id, &describe(image)?, *owner),
            _ => Err(operation.foreign()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn find(client: &Client, lookup: Lookup<'_>) -> Result<Option<Image>, ProviderError> {
    let operation = "observe the EC2 machine image";
    let found = client
        .describe_images()
        .set_owners(own_account(lookup))
        .include_disabled(true)
        .filters(selection("image-id", lookup))
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(read_error(operation))?;
    unique(found, lookup, operation)
}

fn describe(native: &Image) -> Result<Found<()>, ProviderError> {
    let id = native.image_id().ok_or_else(|| ProviderError::sdk(Provider::Aws, "observe EC2 image identity")("the provider omitted the image ID"))?;
    Ok(Found::new(id, id, tagged_owner(native.tags()), native.state() == Some(&ImageState::Available), ()))
}
