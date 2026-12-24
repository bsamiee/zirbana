use core::future::ready;

use async_trait::async_trait;
use futures::{FutureExt, StreamExt, TryStreamExt};
use google_cloud_compute_v1::client::Images;
use google_cloud_compute_v1::model::{self, GlobalSetLabelsRequest, image};
use oci_spec::image::Arch;
use uuid::Uuid;
use zirbana_accounts::compute_engine::Location as Place;
use zirbana_accounts::google::{Project, items, optional};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, ProviderError, Refusal, Replay, Submission, Supplier};

use super::Image;
use crate::disks::google::bytes;
use crate::machines::Machine;
use crate::machines::google::{PROVIDER, marked, marks, named, submit, zone_of};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Image> for Project {
    fn list(&self) -> Discovery<'_, Image> {
        let rows = async move {
            let client = self.client.open(Images::builder()).await?;
            Ok::<_, ProviderError>(items(client.list().set_project(&self.id).by_item()).map_err(ProviderError::sdk(PROVIDER, "list the Compute Engine images")))
        };
        rows.into_stream().try_flatten().and_then(|native| ready(observe(native))).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Image>>, ProviderError> {
        let answer = self.client.open(Images::builder()).await?.get().set_project(&self.id).set_image(lookup.name("resource")).send().await;
        optional(answer, "read the Compute Engine image")?.map(observe).transpose()
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        let boot = machine.observed.disks.iter().find(|disk| disk.boot).and_then(|disk| disk.id.as_deref());
        let boot = boot.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("an image needs a persistent boot disk")))?;
        let name = Lookup::Owner(owner).name("resource").into_owned();
        let source = format!("projects/{}/zones/{}/disks/{boot}", self.id, zone_of(self, &machine.location)?);
        let body = model::Image::new().set_name(&name).set_source_disk(source).set_labels(marks(owner));
        let operation = submit!(self, Place::Global, self.client.open(Images::builder()).await?.insert().set_body(body), owner, "capture the Compute Engine image")?;
        Ok(Submission::new(name, operation))
    }

    async fn mark(&self, found: &Observation<Image>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (client, id) = (self.client.open(Images::builder()).await?, &found.identity.id);
        let held = optional(client.get().set_project(&self.id).set_image(id).send().await, "read the Compute Engine image")?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let body = GlobalSetLabelsRequest::new().set_or_clear_label_fingerprint(held.label_fingerprint).set_labels(held.labels.into_iter().chain(marks(owner)));
        submit!(self, Place::Global, client.set_labels().set_resource(id).set_body(body), "label the Compute Engine image with its owner").map(Some)
    }

    async fn delete(&self, found: &Observation<Image>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = self.client.open(Images::builder()).await?.delete().set_image(&found.identity.id);
        submit!(self, Place::Global, call, request, "delete the Compute Engine image").map(Some)
    }
}

fn observe(native: model::Image) -> Result<Observation<Image>, ProviderError> {
    let (name, immutable) = named(native.name.as_ref(), native.id)?;
    let observed = Image {
        architecture: match native.architecture {
            Some(image::Architecture::Arm64) => Some(Arch::ARM64),
            Some(image::Architecture::X8664) => Some(Arch::Amd64),
            _ => None,
        },
        minimum_disk_bytes: bytes(native.disk_size_gb),
        created_at: native.creation_timestamp.and_then(|at| at.parse().ok()),
    };
    Ok(Observation {
        name: Some(name.clone()),
        failure: (native.status == Some(image::Status::Failed)).then(|| "capturing the Compute Engine image failed".to_owned()),
        ..Observation::new(name, immutable, marked(&native.labels), native.status == Some(image::Status::Ready), observed)
    })
}
