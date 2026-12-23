use core::num::NonZero;

use itertools::Itertools;
use serde::Deserialize;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{ActionId, Client, omitted};
use zirbana_accounts::{Progress, Provider, ProviderError};

use crate::disks::digitalocean::{SnapshotId, find_snapshot};
use crate::machines::MachineIdentity;
use crate::machines::digitalocean::{droplet_id, existing, find, owner_tag, owns, start_action};
use crate::resource::{Found, Identity, Lookup, Operation, Submitted};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Images {
    client: Client,
}

impl Images {
    #[must_use]
    pub const fn new(client: Client) -> Self { Self { client } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>, machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> {
        match (lookup, machine) {
            (Lookup::Id(id), _) => {
                let id = id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the Droplet image ID"))?;
                let found = find_snapshot(&self.client, SnapshotId::Droplet(id)).await?;
                Ok(found.map(|image| Found::new(&image.id, &image.id, image.owner().or_else(|| named_owner(&image.name)), true, ())))
            }
            (Lookup::Owner(owner), Some(machine)) => recover(&self.client, droplet_id(machine)?, &image_name(owner), &owner_tag(machine.owner(PROVIDER)?)).await.map(|found| {
                found.map(|id| {
                    let id = id.to_string();
                    Found::new(&id, &id, Some(owner), true, ())
                })
            }),
            (Lookup::Owner(_), None) => Ok(None),
        }
    }

    pub(crate) async fn create(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let id = droplet_id(machine)?;
        owns(&existing(&self.client, id).await?, &owner_tag(machine.owner(PROVIDER)?))?;
        let body = serde_json::json!({ "type": "snapshot", "name": image_name(owner) });
        let action = start_action(&self.client, &["droplets", machine.id, "actions"], &body).await?;
        Ok(Submitted { id: None, operation: Some(Operation::Digitalocean(action)) })
    }

    pub(crate) async fn delete(&self, image: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.client.delete(["snapshots", &image.id]).await.map(|()| Submitted::new(&image.id, None))
    }

    pub(crate) async fn status(&self, action: &ActionId) -> Result<Progress, ProviderError> { self.client.action(*action).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn recover(client: &Client, droplet: NonZero<u64>, name: &str, ownership: &str) -> Result<Option<NonZero<u64>>, ProviderError> {
    #[derive(Deserialize)]
    struct DropletSnapshot {
        id: NonZero<u64>,
        name: String,
        #[serde(rename = "type")]
        kind: String,
    }
    #[derive(Deserialize)]
    struct DropletSnapshots {
        snapshots: Vec<DropletSnapshot>,
    }

    let operation = "recover a Droplet snapshot";
    let source = find(client, droplet).await?.ok_or_else(|| omitted(operation, format_args!("Droplet {droplet}")))?;
    owns(&source, ownership)?;
    let snapshots = client.list(["droplets", &droplet.to_string(), "snapshots"], [], |rows: DropletSnapshots| rows.snapshots).await?;
    snapshots
        .into_iter()
        .filter(|snapshot| snapshot.kind == "snapshot" && snapshot.name == name)
        .map(|snapshot| snapshot.id)
        .unique()
        .at_most_one()
        .map_err(|_| ProviderError::sdk(PROVIDER, operation)(format!("Droplet {droplet} has multiple snapshots named {name}")))
}

fn image_name(owner: Uuid) -> String { format!("image-{}", owner.simple()) }

fn named_owner(name: &str) -> Option<Uuid> { name.strip_prefix("image-")?.parse().ok() }
