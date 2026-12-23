use azure_core::http::Url;
use azure_core::http::poller::PollerStatus;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, Client, Operation, Reference, Resource, identified_url, resource_url};
use zirbana_accounts::{Progress, Provider, ProviderError};

use crate::machines::MachineIdentity;
use crate::machines::azure::{Location, OWNER_TAG, create_resource, delete_resource, omitted, owned, owns, recovered, require_region, same_id, tagged_owner};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Images {
    client: Client,
    location: Location,
    resource_group: String,
}

impl Images {
    #[must_use]
    pub const fn new(client: Client, location: Location, resource_group: String) -> Self { Self { client, location, resource_group } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>, machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> {
        let found = lookup
            .resolve(
                async |id| self.client.find(&self.url(id)?).await,
                async |owner| match machine {
                    Some(machine) => self.recover(machine.id, owner).await,
                    None => Ok(None),
                },
            )
            .await?;
        found
            .map(|held: Resource<Image>| {
                require_region(held.location.as_deref(), &self.location.region)?;
                let id = held.id.as_deref().ok_or_else(|| omitted("image ARM ID"))?;
                let properties = held.properties.as_ref().ok_or_else(|| omitted("image properties"))?;
                Ok(Found::new(id, id, tagged_owner(&held), properties.provisioning_state == Some(PollerStatus::Succeeded), ()))
            })
            .transpose()
    }

    pub(crate) async fn create(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> {
        owned(&self.client, &self.location, machine).await?;
        let url = self.owned_url(owner)?;
        match self.recover(machine.id, owner).await? {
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

    pub(crate) async fn delete(&self, image: &Identity, owner: Uuid, request: Uuid) -> Result<Submitted, ProviderError> {
        let url = self.url(&image.id)?;
        match self.client.find::<Resource<Image>>(&url).await? {
            None => Ok(Submitted::new(&image.id, None)),
            Some(held) if owns(&url, owner, &held) => delete_resource(&self.client, &image.id, &url, held.etag.as_deref(), request).await,
            Some(_) => Err(ProviderError::configuration(Provider::Azure, &image.id, "the image has another owner")),
        }
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Progress::from_operation(operation.is_finished(&self.client).await) }

    async fn recover(&self, machine: &str, owner: Uuid) -> Result<Option<Resource<Image>>, ProviderError> {
        let url = self.owned_url(owner)?;
        let found: Option<Resource<Image>> = self.client.find(&url).await?;
        found
            .map(|found| {
                let source = found.properties.as_ref().and_then(|image| image.source_virtual_machine.as_ref()?.id.as_deref());
                (owns(&url, owner, &found) && same_id(source, Some(machine)))
                    .then_some(found)
                    .ok_or_else(|| ProviderError::sdk(Provider::Azure, "recover the Azure machine image")(format!("{} has a different owner or source", url.path())))
            })
            .transpose()
    }

    fn url(&self, id: &str) -> Result<Url, ProviderError> { identified_url(&self.location.subscription, id, "Microsoft.Compute", "images", COMPUTE_API) }

    fn owned_url(&self, owner: Uuid) -> Result<Url, ProviderError> {
        let name = format!("resource-{}", owner.simple());
        resource_url(&self.location.subscription, &["resourceGroups", &self.resource_group, "providers", "Microsoft.Compute", "images", &name], COMPUTE_API)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Image {
    source_virtual_machine: Option<Reference>,
    provisioning_state: Option<PollerStatus>,
}
