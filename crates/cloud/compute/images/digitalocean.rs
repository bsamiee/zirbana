use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};

use super::ImageProvider;
use crate::disks::digitalocean::{Snapshot, Snapshots};
use crate::machines::digitalocean::{Region, unique};
use crate::machines::{Instance, MachineIdentity};
use crate::resource::{Lookup, Observation, Submission};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl ImageProvider for Region {
    async fn read(&self, lookup: Lookup<'_>, _: Option<MachineIdentity<'_>>) -> Result<Option<Observation<()>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => self.find_snapshot(id, "droplet").await,
            Lookup::Owner(owner) => {
                let taken = self.client.list(["snapshots"], [("resource_type", "droplet")], |page: Snapshots| page.snapshots).await?;
                unique(taken.into_iter().filter(|image| image.name == image_name(owner)), lookup).map(|image| image.map(Snapshot::describe))
            }
        }
    }

    async fn create(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Submission, ProviderError> {
        let operation = self.client.act(["droplets", &machine.identity.id, "actions"], &json!({ "type": "snapshot", "name": image_name(owner) })).await?;
        Ok(Submission { id: None, operation: Some(operation) })
    }

    async fn delete(&self, image: &Observation<()>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["snapshots", &image.identity.id]).await.map(|()| None) }
}

fn image_name(owner: Uuid) -> String { format!("image-{}", owner.simple()) }
