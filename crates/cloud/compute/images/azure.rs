use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use oci_spec::image::Arch;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, Resource, ResourceType, Subscription};
use zirbana_accounts::{Kind, Observation, Owner, ProviderError, Refusal, Submission};

use super::Image;
use crate::disks::bytes;
use crate::machines::Machine;
use crate::machines::azure::{InstanceView, PROVIDER};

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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    security_profile: Option<SecurityProfile>,
    instance_view: Option<InstanceView>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecurityProfile {
    security_type: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Image {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "images", version: COMPUTE_API };

    async fn observe(_: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let image = native.decode::<ManagedImage>()?;
        let size = image.storage_profile.and_then(|storage| storage.os_disk?.size);
        let observed = Self { architecture: Some(Arch::Amd64), minimum_disk_bytes: bytes(size), created_at: None };
        let id = native.id.clone();
        native.observe(id, image.provisioning_state.as_ref(), observed)
    }

    async fn create(subscription: &Subscription, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        let mut url = subscription.url(<Machine as Kind<Subscription>>::ENDPOINT, id)?;
        url.query_pairs_mut().append_pair("$expand", "instanceView");
        let source = subscription.client.get::<Resource<Source>>(url).await?.properties.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        let security = source.security_profile.and_then(|profile| profile.security_type);
        let view = match (security.as_deref(), source.instance_view) {
            _ if machine.observed.hardware.architectures.contains(&Arch::ARM64) => Err(Refusal::Unsupported("a managed image holds no Arm machine. Capture it in an Azure Compute Gallery")),
            (Some("TrustedLaunch" | "ConfidentialVM"), _) =>
                Err(Refusal::Unsupported("a managed image holds only a machine of security type `Standard`. Change it before it is generalized, or capture it in an Azure Compute Gallery")),
            (_, Some(view)) if view.is_generalized() => Ok(view),
            _ => Err(Refusal::State("an image is captured from a stopped and generalized virtual machine, which never starts again")),
        };
        let view = view.map_err(|refusal| PROVIDER.refuse(id, refusal))?;
        let body = json!({
            "location": machine.location.region,
            "properties": { "sourceVirtualMachine": { "id": id }, "hyperVGeneration": view.hyper_v_generation }
        });
        subscription.put::<Self>(&Owner::name("resource", owner), owner, body).await
    }
}
