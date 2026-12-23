use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model::{Image, image};
use google_cloud_gax::options::RequestOptionsBuilder;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::google::{Client, Location, Operation, optional};
use zirbana_accounts::{Progress, Provider, ProviderError};

use crate::disks::google::{found_as, recovered, resource_name};
use crate::machines::MachineIdentity;
use crate::machines::google::{OWNER_LABEL, Zone, instances, labelled_owner, numeric, owned, submitted};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Images {
    client: Client,
    zone: Zone,
}

impl Images {
    #[must_use]
    pub const fn new(client: Client, zone: Zone) -> Self { Self { client, zone } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>, _machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> {
        let client = images(&self.client).await?;
        let get = async |name: &str| optional(client.get().set_project(&self.zone.project).set_image(name).send().await, "observe the Compute Engine image");
        let found = lookup
            .resolve(
                async |name| get(name).await,
                async |owner| {
                    let name = resource_name(owner);
                    recovered(get(&name).await?, &name, owner, |image| (image.name.as_deref(), labelled_owner(&image.labels)))
                },
            )
            .await?;
        found.map(|held| found_as(held.name, held.id, labelled_owner(&held.labels), held.status == Some(image::Status::Ready), ())).transpose()
    }

    pub(crate) async fn create(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let current = owned(&instances(&self.client).await?, &self.zone, machine).await?;
        let boot = current
            .disks
            .iter()
            .filter(|disk| disk.boot == Some(true))
            .exactly_one()
            .ok()
            .and_then(|disk| disk.source.as_deref())
            .ok_or_else(|| ProviderError::configuration(Provider::Google, machine.id, "an image requires a single persistent boot disk"))?;
        let name = resource_name(owner);
        let answer = images(&self.client)
            .await?
            .insert()
            .set_project(&self.zone.project)
            .set_request_id(owner.to_string())
            .with_idempotency(true)
            .set_body(Image::new().set_name(&name).set_source_disk(boot).set_labels([(OWNER_LABEL, owner.to_string())]))
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "capture the Compute Engine image"))
            .map_err(ProviderError::mutation)?;
        submitted(&self.zone.project, Location::Global, &name, None, owner, answer)
    }

    pub(crate) async fn delete(&self, image: &Identity, _owner: Uuid, request: Uuid) -> Result<Submitted, ProviderError> {
        let answer = images(&self.client)
            .await?
            .delete()
            .set_project(&self.zone.project)
            .set_image(&image.id)
            .set_request_id(request.to_string())
            .with_idempotency(true)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "delete the Compute Engine image"))
            .map_err(ProviderError::mutation)?;
        submitted(&self.zone.project, Location::Global, &image.id, Some(numeric(&image.immutable)?), request, answer)
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Progress::from_operation(operation.is_finished(&self.client).await) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn images(client: &Client) -> Result<client::Images, ProviderError> { client.open(async |credentials| client::Images::builder().with_credentials(credentials).build().await).await }
