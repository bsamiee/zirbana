use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};

use super::ImageProvider;
use crate::machines::azure::{ResourceGroup, ResourceType, tagged_owner};
use crate::machines::{Instance, MachineIdentity};
use crate::resource::{Lookup, Observation, Submission};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Image {
    provisioning_state: Option<PollerStatus>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl ImageProvider for ResourceGroup {
    async fn read(&self, lookup: Lookup<'_>, _: Option<MachineIdentity<'_>>) -> Result<Option<Observation<()>>, ProviderError> {
        let found = self.find::<Image>(ResourceType::IMAGES, lookup).await?;
        Ok(found.map(|(id, native)| {
            let ready = native.properties.as_ref().is_some_and(|image| image.provisioning_state == Some(PollerStatus::Succeeded));
            let owner = tagged_owner(&native);
            Observation { revision: native.etag, ..Observation::new(id.clone(), id, owner, ready, ()) }
        }))
    }

    async fn create(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Submission, ProviderError> {
        self.create_resource(ResourceType::IMAGES, owner, &json!({ "properties": { "sourceVirtualMachine": { "id": machine.identity.id } } })).await
    }

    async fn delete(&self, image: &Observation<()>, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.change(ResourceType::IMAGES, Method::Delete, image, request, None).await }
}
