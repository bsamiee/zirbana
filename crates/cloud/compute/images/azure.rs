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
    #[serde(default)]
    storage_profile: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    #[serde(default)]
    security_profile: Value,
    instance_view: Option<InstanceView>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Image {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "images", version: COMPUTE_API };

    async fn observe(_: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let image = native.decode::<ManagedImage>()?;
        let size = image.storage_profile.pointer("/osDisk/diskSizeGB").and_then(Value::as_u64);
        let observed = Self { architecture: Some(Arch::Amd64), minimum_disk_bytes: bytes(size), created_at: None };
        let id = native.id.clone();
        native.observe(id, image.provisioning_state.as_ref(), observed)
    }

    async fn create(subscription: &Subscription, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        let source = <Machine as Kind<Subscription>>::fetch(subscription, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?.decode::<Source>()?;
        let security = source.security_profile.get("securityType").and_then(Value::as_str);
        let view = match (security, source.instance_view) {
            _ if machine.observed.hardware.architectures.contains(&Arch::ARM64) => Err(Refusal::Unsupported("a managed image holds no Arm machine. Capture it in an Azure Compute Gallery")),
            (Some("TrustedLaunch" | "ConfidentialVM"), _) => Err(Refusal::Unsupported(
                "a managed image holds only a machine of security type `Standard`. Launch it so, change it before it is generalized, or capture it in an Azure Compute Gallery",
            )),
            (_, Some(view)) if view.has("OSState/generalized") => Ok(view),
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
