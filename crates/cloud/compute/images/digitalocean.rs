use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::rest::Kind;
use zirbana_accounts::{Observation, Owner, ProviderError, Replay, Submission};

use super::Image;
use crate::disks::bytes;
use crate::disks::digitalocean::Taken;
use crate::machines::Machine;
use crate::machines::digitalocean::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for Image {
    const ENDPOINT: Endpoint = Endpoint { collection: |_| "snapshots", listings: &[("snapshots", &[("resource_type", "droplet")])], tagged_as: Some("image") };
    const REPLAY: Replay = Replay::Mark;

    async fn observe(team: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let describe = |taken: &Taken| Self { architecture: None, minimum_disk_bytes: bytes(taken.min_disk_size), created_at: taken.created_at };
        PROVIDER.decode::<Taken>(native)?.observe(team, ("droplet", "image"), describe)
    }

    async fn create(team: &Team, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let started = team.act::<Machine>(&machine.identity.id, json!({ "type": "snapshot", "name": Owner::name("image", owner) })).await?;
        Ok(Submission { id: None, operation: Some(started) })
    }
}
