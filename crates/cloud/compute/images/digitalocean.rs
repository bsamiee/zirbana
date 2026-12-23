use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::{Provider, ProviderError};

use crate::disks::digitalocean::{SnapshotKind, Snapshots, find_snapshot};
use crate::machines::MachineIdentity;
use crate::machines::digitalocean::{Region, droplet_id, existing, owner_tag, owns, start_action};
use crate::resource::{Found, Identity, Lookup, Operation, Submitted};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Region {
    pub(crate) async fn read_image(&self, lookup: Lookup<'_>, _machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> {
        let found = match lookup {
            Lookup::Id(id) => find_snapshot(&self.client, id, SnapshotKind::Droplet).await?,
            Lookup::Owner(owner) => {
                let name = image_name(owner);
                let taken = self.client.list(["snapshots"], [("resource_type", "droplet")], |page: Snapshots| page.snapshots).await?;
                taken.into_iter().filter(|image| image.name == name).at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, &name))?
            }
        };
        Ok(found.map(|image| Found::new(&image.id, &image.id, image.owner().or_else(|| image.name.strip_prefix("image-")?.parse().ok()), true, ())))
    }

    pub(crate) async fn create_image(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let id = droplet_id(machine)?;
        owns(&existing(&self.client, id).await?, &owner_tag(machine.owner(PROVIDER)?))?;
        let body = serde_json::json!({ "type": "snapshot", "name": image_name(owner) });
        let action = start_action(&self.client, &["droplets", machine.id, "actions"], &body).await?;
        Ok(Submitted { id: None, operation: Some(Operation::Digitalocean(action)) })
    }

    pub(crate) async fn delete_image(&self, image: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.client.delete(["snapshots", &image.id]).await.map(|()| Submitted::unchanged(&image.id))
    }
}

fn image_name(owner: Uuid) -> String { format!("image-{}", owner.simple()) }
