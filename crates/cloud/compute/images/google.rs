use async_trait::async_trait;
use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model::{Image, image};
use google_cloud_gax::options::RequestOptionsBuilder;
use uuid::Uuid;
use zirbana_accounts::google::{Location, optional};
use zirbana_accounts::{Operation, ProviderError};

use super::ImageProvider;
use crate::machines::google::{Zone, found_as, labels, name_of, owned, refused, submit};
use crate::machines::{Instance, MachineIdentity};
use crate::resource::{Found, Lookup, Submitted};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl ImageProvider for Zone {
    async fn read(&self, lookup: Lookup<'_>, _: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> {
        let answer = self.images().await?.get().set_project(&self.project).set_image(name_of("resource", lookup)).send().await;
        let found = owned(optional(answer, "read the Compute Engine image")?, lookup, |found: &Image| &found.labels)?;
        found.map(|held| found_as(held.name, held.id, &held.labels, held.status == Some(image::Status::Ready), ())).transpose()
    }

    async fn create(&self, machine: &Found<Instance>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let boot = machine.observed.disks.iter().find(|disk| disk.boot).and_then(|disk| disk.id.as_deref()).ok_or_else(|| refused(&machine.identity.id, "an image needs a persistent boot disk"))?;
        let name = name_of("resource", Lookup::Owner(owner));
        let body = Image::new().set_name(&name).set_source_disk(format!("projects/{}/zones/{}/disks/{boot}", self.project, self.name)).set_labels(labels(owner));
        let operation = submit!(self, Location::Global, self.images().await?.insert().set_body(body), owner, "capture the Compute Engine image")?;
        Ok(Submitted::new(name, operation))
    }

    async fn delete(&self, image: &Found<()>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        submit!(self, Location::Global, self.images().await?.delete().set_image(&image.identity.id), request, "delete the Compute Engine image").map(Some)
    }
}

impl Zone {
    async fn images(&self) -> Result<client::Images, ProviderError> { self.client.open(async |credentials| client::Images::builder().with_credentials(credentials).build().await).await }
}
