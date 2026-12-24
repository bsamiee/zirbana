use async_trait::async_trait;
use bytesize::ByteSize;
use futures::{StreamExt, TryStreamExt};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, ProviderError, Replay, Submission, Supplier};

use super::Image;
use crate::disks::digitalocean::{Taken, taken};
use crate::machines::Machine;
use crate::machines::digitalocean::{PROVIDER, mark};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Image> for Team {
    fn list(&self) -> Discovery<'_, Image> { self.client.rows::<Taken>(["snapshots"], [("resource_type", "droplet")]).map_ok(|taken| taken.observe(self, image)).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Image>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => Ok(taken(self, id, "droplet").await?.map(|taken| taken.observe(self, image))),
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
        }
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "type": "snapshot", "name": Lookup::Owner(owner).name("image") });
        self.client.act(["droplets", &machine.identity.id, "actions"], &body).await.map(|operation| Submission { id: None, operation: Some(operation) })
    }

    async fn mark(&self, found: &Observation<Image>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { mark(self, "image", &found.identity.id, owner).await }

    async fn delete(&self, found: &Observation<Image>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["snapshots", &found.identity.id]).await.map(|()| None) }
}

fn image(taken: &Taken) -> Image { Image { architecture: None, minimum_disk_bytes: taken.min_disk_size.map(|size| ByteSize::gib(size).as_u64()), created_at: taken.created_at() } }
