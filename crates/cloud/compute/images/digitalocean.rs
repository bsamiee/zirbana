use async_trait::async_trait;
use bytesize::ByteSize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Collection, Team};
use zirbana_accounts::{Lookup, Observation, ProviderError, Submission};

use super::Image;
use crate::disks::digitalocean::Taken;
use crate::machines::Machine;
use crate::machines::digitalocean::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Collection for Image {
    const LISTINGS: &'static [(&'static str, &'static [(&'static str, &'static str)])] = &[("snapshots", &[("resource_type", "droplet")])];
    const TAGGED: Option<&'static str> = Some("image");

    fn observe(team: &Team, _: &str, native: Value) -> Result<Option<Observation<Self>>, ProviderError> {
        let taken = PROVIDER.decode::<Taken>(native)?;
        let minimum = |size| ByteSize::gib(size).as_u64();
        Ok(taken.observe(team, ("droplet", "image"), |taken| Self { architecture: None, minimum_disk_bytes: taken.min_disk_size.map(minimum), created_at: taken.created_at }))
    }

    async fn create(team: &Team, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let started = team.act::<Machine>(&machine.identity.id, json!({ "type": "snapshot", "name": Lookup::Owner(owner).name("image") })).await?;
        Ok(Submission { id: None, operation: Some(started) })
    }
}
