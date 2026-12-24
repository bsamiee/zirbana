use core::net::IpAddr;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::rest::Kind;
use zirbana_accounts::{Location, Observation, Operation, ProviderError, Replay, Submission};

use super::{Address, AddressFamily, Change, Request};
use crate::disks::Attachment;
use crate::machines::digitalocean::{PROVIDER, RegionSlug, numeric};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Reserved {
    ip: IpAddr,
    region: Option<RegionSlug>,
    region_slug: Option<String>,
    project_id: Option<String>,
    #[serde(rename = "reserved_at")]
    since: Option<String>,
    locked: Option<bool>,
    droplet: Option<Assignee>,
}

#[derive(Deserialize)]
struct Assignee {
    id: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for Address {
    const ENDPOINT: Endpoint =
        Endpoint { names: |id| if id.contains(':') { &["reserved_ipv6"] } else { &["reserved_ips"] }, listings: &[("reserved_ips", &[]), ("reserved_ipv6", &[])], tagged_as: None };
    const REPLAY: Replay = Replay::Never;
    const MARKS: bool = false;

    async fn observe(_: &Team, _: String, native: Value) -> Result<Option<Observation<Self>>, ProviderError> {
        let address = PROVIDER.decode::<Reserved>(native)?;
        let id = address.ip.to_string();
        let immutable = address.since.or(address.project_id).map_or_else(|| id.clone(), |mark| format!("{id}@{mark}"));
        let assigned = address.droplet.map(|droplet| Attachment { machine: droplet.id.to_string(), interface: None });
        let location = Location { region: address.region_slug.or_else(|| address.region.map(|region| region.slug)), zone: None };
        let observed = Self { ip: Some(address.ip), assigned: assigned.into_iter().collect() };
        Ok(Some(Observation { location, ..Observation::new(id, immutable, None, address.locked != Some(true), observed) }))
    }

    async fn create(team: &Team, request: Request<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        let (path, body) = match (request.family, request.machine) {
            (AddressFamily::Ipv4, Some(machine)) => ("reserved_ips", json!({ "droplet_id": numeric(&machine.identity.id)? })),
            (AddressFamily::Ipv4, None) => ("reserved_ips", json!({ "region": team.region()? })),
            (AddressFamily::Ipv6, _) => ("reserved_ipv6", json!({ "region_slug": team.region()? })),
        };
        team.post::<Self>(&[path], body).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = match change {
            Change::Assign(place) | Change::Move { to: place, .. } => json!({ "type": "assign", "droplet_id": numeric(&place.machine.identity.id)? }),
            Change::Unassign(_) => json!({ "type": "unassign" }),
        };
        team.act::<Self>(&found.identity.id, body).await.map(Some)
    }
}
