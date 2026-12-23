use async_trait::async_trait;
use aws_sdk_ec2::types::{ImageState, ResourceType};
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Operation, ProviderError};

use super::ImageProvider;
use crate::machines::aws::{Effect, PROVIDER, Region, once, own_account, owner_tags, refused, selection, tagged_owner, unique};
use crate::machines::{Instance, MachineIdentity, PowerState};
use crate::resource::{Lookup, Observation, Submission};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl ImageProvider for Region {
    async fn read(&self, lookup: Lookup<'_>, _: Option<MachineIdentity<'_>>) -> Result<Option<Observation<()>>, ProviderError> { self.read_image(lookup, false).await }

    async fn create(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        (machine.observed.power == PowerState::Stopped).ok_or_else(|| refused(id, "an image is captured from a stopped instance"))?;
        let tags = [ResourceType::Image, ResourceType::Snapshot].map(|kind| owner_tags(kind, owner)).to_vec();
        let request = self.client.create_image().instance_id(id).name(format!("image-{}", owner.simple())).no_reboot(true).set_tag_specifications(Some(tags));
        let created = request.customize().config_override(once()).send().await.map_err(write_error("capture the EC2 image"))?;
        let image = created.image_id().ok_or_else(|| ProviderError::incomplete(PROVIDER, "the captured EC2 image").unconfirmed())?;
        Ok(Submission::new(image, Effect::Create.on(image)))
    }

    async fn delete(&self, image: &Observation<()>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &image.identity.id;
        self.client.deregister_image().image_id(id).delete_associated_snapshots(false).send().await.map_err(write_error("deregister the EC2 image"))?;
        Ok(Some(Effect::Delete.on(id)))
    }
}

impl Region {
    pub(crate) async fn read_image(&self, lookup: Lookup<'_>, refuses_failure: bool) -> Result<Option<Observation<()>>, ProviderError> {
        let request = self.client.describe_images().set_owners(own_account(lookup)).include_disabled(true).filters(selection("image-id", lookup));
        let found = request.into_paginator().items().send().try_collect().await.map_err(read_error("read the EC2 image"))?;
        let Some(found) = unique(found.into_iter().filter(|image| image.state() != Some(&ImageState::Deregistered)), lookup)? else { return Ok(None) };
        let id = found.image_id().ok_or_else(|| ProviderError::incomplete(PROVIDER, lookup))?;
        let is_failed = matches!(found.state(), Some(ImageState::Error | ImageState::Failed | ImageState::Invalid | ImageState::Disabled));
        (!refuses_failure || !is_failed).ok_or_else(|| refused(id, "capturing the EC2 image failed"))?;
        Ok(Some(Observation::new(id, id, tagged_owner(found.tags()), found.state() == Some(&ImageState::Available), ())))
    }
}
