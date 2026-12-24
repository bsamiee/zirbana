use core::future::ready;

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use bytesize::ByteSize;
use futures::{StreamExt, TryStreamExt};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, Subscription};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, ProviderError, Refusal, Replay, Submission, Supplier};

use super::Image;
use crate::machines::Machine;
use crate::machines::azure::{IMAGES, InstanceView, PROVIDER, instance_view};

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
impl Supplier<Image> for Subscription {
    fn list(&self) -> Discovery<'_, Image> { self.list::<ManagedImage>(IMAGES).and_then(|native| ready(observe(native))).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Image>>, ProviderError> { self.find::<ManagedImage>(IMAGES, lookup, None).await?.map(observe).transpose() }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        let view = instance_view(self, id).await?.filter(InstanceView::is_generalized);
        let view = view.ok_or_else(|| PROVIDER.refuse(id, Refusal::State("an image is captured from a stopped and generalized virtual machine")))?;
        let body = json!({ "properties": { "sourceVirtualMachine": { "id": id }, "hyperVGeneration": view.hyper_v_generation } });
        self.create(IMAGES, &Lookup::Owner(owner).name("resource"), owner, body).await
    }

    async fn mark(&self, found: &Observation<Image>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.mark(IMAGES, &found.identity.id, owner).await }

    async fn delete(&self, found: &Observation<Image>, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.change(IMAGES, Method::Delete, found, request, None).await }
}

fn observe(native: Resource<ManagedImage>) -> Result<Observation<Image>, ProviderError> {
    native.observe(|native, image| {
        let size = image.storage_profile.as_ref().and_then(|storage| storage.os_disk.as_ref()?.size);
        let observed = Image { architecture: None, minimum_disk_bytes: size.map(|size| ByteSize::gib(size).as_u64()), created_at: None };
        Some((native.id.clone()?, image.provisioning_state.clone(), observed))
    })
}
