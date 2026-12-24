use async_trait::async_trait;
use bytesize::ByteSize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::rest::Kind;
use zirbana_accounts::{Lookup, Observation, ProviderError, Replay, Submission};

use super::Image;
use crate::disks::digitalocean::Taken;
use crate::machines::Machine;
use crate::machines::digitalocean::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for Image {
    const ENDPOINT: Endpoint = Endpoint { names: |_| &["snapshots"], listings: &[("snapshots", &[("resource_type", "droplet")])], tagged_as: Some("image") };
    const REPLAY: Replay = Replay::Mark;

    async fn observe(team: &Team, _: String, native: Value) -> Result<Option<Observation<Self>>, ProviderError> {
        let taken = PROVIDER.decode::<Taken>(native)?;
        let minimum = |size| ByteSize::gib(size).as_u64();
        Ok(taken.observe(team, ("droplet", "image"), |taken| Self { architecture: None, minimum_disk_bytes: taken.min_disk_size.map(minimum), created_at: taken.created_at }))
    }

    async fn create(team: &Team, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let started = team.act::<Machine>(&machine.identity.id, json!({ "type": "snapshot", "name": Lookup::Owner(owner).name("image") })).await?;
        Ok(Submission { id: None, operation: Some(started) })
    }
}
