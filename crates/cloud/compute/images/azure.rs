use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, Resource, ResourceType, Subscription};
use zirbana_accounts::{Kind, Observation, Owner, ProviderError, Refusal, Submission};

use super::Image;
use crate::disks::bytes;
use crate::machines::Machine;
use crate::machines::azure::{InstanceView, PROVIDER, instance_view};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedImage {
    provisioning_state: Option<PollerStatus>,
    storage_profile: Option<StorageProfile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StorageProfile {
    os_disk: Option<BootDisk>,
}

#[derive(Deserialize)]
struct BootDisk {
    #[serde(rename = "diskSizeGB")]
    size: Option<u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Image {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "images", version: COMPUTE_API };

    async fn observe(_: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let image = native.decode::<ManagedImage>()?;
        let size = image.storage_profile.and_then(|storage| storage.os_disk?.size);
        let observed = Self { architecture: None, minimum_disk_bytes: bytes(size), created_at: None };
        let id = native.id.clone();
        native.observe(id, image.provisioning_state.as_ref(), observed)
    }

    async fn create(subscription: &Subscription, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        let view = instance_view(subscription, id).await?.filter(InstanceView::is_generalized);
        let view = view.ok_or_else(|| PROVIDER.refuse(id, Refusal::State("an image is captured from a stopped and generalized virtual machine")))?;
        let body = json!({
            "properties": { "sourceVirtualMachine": { "id": id }, "hyperVGeneration": view.hyper_v_generation }
        });
        subscription.put::<Self>(&Owner::name("resource", owner), owner, body).await
    }
}
