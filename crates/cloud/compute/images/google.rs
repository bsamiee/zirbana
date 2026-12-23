use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model::{Image, image};
use google_cloud_gax::options::RequestOptionsBuilder;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::google::{Client, Location, optional};
use zirbana_accounts::{Provider, ProviderError};

use crate::disks::google::{found_as, recovered, resource_name};
use crate::machines::MachineIdentity;
use crate::machines::google::{OWNER_LABEL, Zone, instances, labelled_owner, numeric, owned, submit, submitted};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

impl Zone {
    pub(crate) async fn read_image(&self, lookup: Lookup<'_>, _machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> {
        let client = images(&self.client).await?;
        let get = async |name: &str| optional(client.get().set_project(&self.project).set_image(name).send().await, "observe the Compute Engine image");
        let found = match lookup {
            Lookup::Id(name) => get(name).await?,
            Lookup::Owner(owner) => {
                let name = resource_name(owner);
                recovered(get(&name).await?, &name, owner, |image| (image.name.as_deref(), labelled_owner(&image.labels)))?
            }
        };
        found.map(|held| found_as(held.name, held.id, labelled_owner(&held.labels), held.status == Some(image::Status::Ready), ())).transpose()
    }

    pub(crate) async fn create_image(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let current = owned(&instances(&self.client).await?, self, machine).await?;
        let boot = current
            .disks
            .iter()
            .filter(|disk| disk.boot == Some(true))
            .exactly_one()
            .ok()
            .and_then(|disk| disk.source.as_deref())
            .ok_or_else(|| ProviderError::configuration(Provider::Google, machine.id, "an image requires a single persistent boot disk"))?;
        let name = resource_name(owner);
        let answer = submit!(
            images(&self.client).await?.insert().set_project(&self.project).set_body(Image::new().set_name(&name).set_source_disk(boot).set_labels([(OWNER_LABEL, owner.to_string())])),
            owner,
            "capture the Compute Engine image"
        )?;
        submitted(&self.project, Location::Global, &name, None, owner, answer)
    }

    pub(crate) async fn delete_image(&self, image: &Identity, _owner: Uuid, request: Uuid) -> Result<Submitted, ProviderError> {
        let answer = submit!(images(&self.client).await?.delete().set_project(&self.project).set_image(&image.id), request, "delete the Compute Engine image")?;
        submitted(&self.project, Location::Global, &image.id, Some(numeric(&image.immutable)?), request, answer)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn images(client: &Client) -> Result<client::Images, ProviderError> { client.open(async |credentials| client::Images::builder().with_credentials(credentials).build().await).await }
