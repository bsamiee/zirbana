use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{DeviceType, Image, ImageState, InstanceStateName, ResourceType};
use aws_types::SdkConfig;
use aws_types::request_id::RequestId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Progress, Provider, ProviderError};

use crate::machines::MachineIdentity;
use crate::machines::aws::{attribute, is_ready, machine_for, owner_filter, owner_tags, tagged_owner, unique, without_retry};
use crate::resource::{self, Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Images {
    client: Client,
    zone: Option<String>,
}

impl Images {
    #[must_use]
    pub fn new(config: &SdkConfig, zone: Option<String>) -> Self { Self { client: Client::new(config), zone } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>, _machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> {
        lookup.resolve(async |id| find(&self.client, id).await, async |owner| recover(&self.client, owner).await).await?.map(|image| describe(&image)).transpose()
    }

    pub(crate) async fn create(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let current = machine_for(&self.client, self.zone.as_deref(), machine).await?;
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
            .map(|image| Operation::submitted(image, &created, Effect::Create(owner)))
            .ok_or_else(|| ProviderError::sdk(Provider::Aws, "read the EC2 image creation")("the provider omitted the image ID").unconfirmed())
    }

    pub(crate) async fn delete(&self, image: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        let response = self.client.deregister_image().image_id(&image.id).delete_associated_snapshots(false).send().await.map_err(write_error("deregister the EC2 image"))?;
        Ok(Operation::submitted(&image.id, &response, Effect::Delete))
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let id = operation.id.as_str();
        let found = find(&self.client, id).await?;
        let state = found.as_ref().and_then(Image::state);
        match (&operation.effect, &found, state) {
            (Effect::Delete, _, None | Some(ImageState::Deregistered)) => Ok(Progress::Finished),
            (Effect::Delete, ..) | (Effect::Create(_), None, _) => Ok(Progress::Pending),
            (Effect::Create(_), Some(_), Some(state @ (ImageState::Error | ImageState::Failed | ImageState::Invalid | ImageState::Disabled | ImageState::Deregistered))) =>
                Err(ProviderError::sdk(Provider::Aws, "observe the EC2 image creation")(format!("the machine image {id} is in state {}", state.as_str()))),
            (Effect::Create(owner), Some(image), _) => is_ready(id, &describe(image)?, *owner).map(Progress::from),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    id: String,
    request: Option<String>,
    effect: Effect,
}

impl Operation {
    fn submitted(id: &str, response: &impl RequestId, effect: Effect) -> Submitted {
        Submitted::new(id, Some(resource::Operation::Ec2Image(Self { id: id.to_owned(), request: response.request_id().map(str::to_owned), effect })))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Effect {
    Create(Uuid),
    Delete,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn find(client: &Client, id: &str) -> Result<Option<Image>, ProviderError> {
    let lookup = "observe the EC2 machine image";
    let found = client.describe_images().include_disabled(true).filters(attribute("image-id", id)).into_paginator().items().send().try_collect().await.map_err(read_error(lookup))?;
    unique(found.into_iter().filter(|item: &Image| item.image_id() == Some(id)), id, lookup)
}

async fn recover(client: &Client, identity: Uuid) -> Result<Option<Image>, ProviderError> {
    let found = client
        .describe_images()
        .owners("self")
        .include_disabled(true)
        .filters(owner_filter(identity))
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(read_error("recover the EC2 machine image"))?;
    unique(found, &identity.to_string(), "recover the EC2 machine image")
}

fn describe(native: &Image) -> Result<Found<()>, ProviderError> {
    let id = native.image_id().ok_or_else(|| ProviderError::sdk(Provider::Aws, "observe EC2 image identity")("the provider omitted the image ID"))?;
    Ok(Found::new(id, id, tagged_owner(native.tags()), native.state() == Some(&ImageState::Available), ()))
}
