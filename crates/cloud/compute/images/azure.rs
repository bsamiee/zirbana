use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};

use super::ImageProvider;
use crate::machines::Instance;
use crate::machines::azure::{InstanceView, ResourceGroup, ResourceType, refused, tagged_owner};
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
    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError> {
        let found = self.find::<Image>(ResourceType::IMAGES, lookup).await?;
        Ok(found.map(|(id, native)| {
            let ready = native.properties.as_ref().is_some_and(|image| image.provisioning_state == Some(PollerStatus::Succeeded));
            let owner = tagged_owner(&native);
            Observation { revision: native.etag, ..Observation::new(id.clone(), id, owner, ready, ()) }
        }))
    }

    async fn create(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        let view = self.virtual_machine(Lookup::Id(id)).await?.and_then(|found| found.observed.1.properties?.instance_view).filter(InstanceView::is_generalized);
        let view = view.ok_or_else(|| refused(id, "an image is captured from a stopped and generalized virtual machine"))?;
        self.create_resource(ResourceType::IMAGES, owner, &json!({ "properties": { "sourceVirtualMachine": { "id": id }, "hyperVGeneration": view.hyper_v_generation } })).await
    }

    async fn delete(&self, image: &Observation<()>, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.change(ResourceType::IMAGES, Method::Delete, image, request, None).await }
}
