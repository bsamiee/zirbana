use core::num::NonZero;

use itertools::Itertools;
use serde::Deserialize;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, omitted};
use zirbana_accounts::{Provider, ProviderError};

use crate::disks::digitalocean::{SnapshotKind, find_snapshot};
use crate::machines::MachineIdentity;
use crate::machines::digitalocean::{Region, droplet_id, existing, find, owner_tag, owns, start_action};
use crate::resource::{Found, Identity, Lookup, Operation, Submitted};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

impl Region {
    pub(crate) async fn read_image(&self, lookup: Lookup<'_>, machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> {
        match (lookup, machine) {
            (Lookup::Id(id), _) => {
                let found = find_snapshot(&self.client, id, SnapshotKind::Droplet).await?;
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
