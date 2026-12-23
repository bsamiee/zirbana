use azure_core::http::poller::PollerStatus;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, Resource};
use zirbana_accounts::{Provider, ProviderError};

use crate::machines::MachineIdentity;
use crate::machines::azure::{OWNER_TAG, ResourceGroup, ResourceType, create_resource, delete_resource, omitted, owned, owns, recovered, require_region, same_id, tagged_owner};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Image {
    source_virtual_machine: Option<Reference>,
    provisioning_state: Option<PollerStatus>,
}

impl Image {
    fn captures(&self, machine: &str) -> bool { same_id(self.source_virtual_machine.as_ref().and_then(|source| source.id.as_deref()), Some(machine)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ResourceGroup {
    pub(crate) async fn read_image(&self, lookup: Lookup<'_>, machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> {
        let found = match (lookup, machine) {
            (Lookup::Id(id), _) => self.client.find(&self.url(ResourceType::IMAGES, id)?).await,
            (Lookup::Owner(owner), Some(machine)) => self.recover(ResourceType::IMAGES, owner, |image: &Image| image.captures(machine.id)).await,
            (Lookup::Owner(_), None) => Ok(None),
        }?;
        found
            .map(|held: Resource<Image>| {
                require_region(held.location.as_deref(), &self.location.region)?;
                let id = held.id.as_deref().ok_or_else(|| omitted("image ARM ID"))?;
                let properties = held.properties.as_ref().ok_or_else(|| omitted("image properties"))?;
                Ok(Found::new(id, id, tagged_owner(&held), properties.provisioning_state == Some(PollerStatus::Succeeded), ()))
            })
            .transpose()
    }

    pub(crate) async fn create_image(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> {
        owned(&self.client, &self.location, machine).await?;
        let url = self.owned_url(ResourceType::IMAGES, owner)?;
        match self.recover(ResourceType::IMAGES, owner, |image: &Image| image.captures(machine.id)).await? {
            Some(current) => require_region(current.location.as_deref(), &self.location.region).map(|()| recovered(&url)),
            None => {
                let settings = json!({
                    "location": self.location.region,
                    "tags": { (OWNER_TAG): owner },
                    "properties": { "sourceVirtualMachine": { "id": machine.id } }
                });
                create_resource(&self.client, &url, &settings, owner).await
            }
        }
    }

    pub(crate) async fn delete_image(&self, image: &Identity, owner: Uuid, request: Uuid) -> Result<Submitted, ProviderError> {
        let url = self.url(ResourceType::IMAGES, &image.id)?;
        match self.client.find::<Resource<Image>>(&url).await? {
            None => Ok(Submitted::unchanged(&image.id)),
            Some(held) if owns(&url, owner, &held) => delete_resource(&self.client, &image.id, &url, held.etag.as_deref(), request).await,
            Some(_) => Err(ProviderError::configuration(Provider::Azure, &image.id, "the image has another owner")),
        }
    }
}
