use core::net::IpAddr;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::{Kind, Location, Observation, Operation, ProviderError, Refusal, Replay, Scope, Submission};

use super::{Address, AddressFamily, Capabilities, Change, Request};
use crate::disks::Attachment;
use crate::machines::digitalocean::{PROVIDER, RegionSlug, numeric};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Reserved {
    ip: IpAddr,
    region: Option<RegionSlug>,
    region_slug: Option<String>,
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
    type Native = Value;

    const ENDPOINT: Endpoint =
        Endpoint { collection: |id| if id.contains(':') { "reserved_ipv6" } else { "reserved_ips" }, listings: &[("reserved_ips", &[]), ("reserved_ipv6", &[])], tagged_as: None };
    const REPLAY: Replay = Replay::Never;
    const MARKS: bool = false;

    fn capabilities() -> Capabilities { Capabilities { moves_directly: true } }

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let address = PROVIDER.decode::<Reserved>(native)?;
        let id = address.ip.to_string();
        let immutable = address.since.map_or_else(|| id.clone(), |since| format!("{id}@{since}"));
        let assigned = address.droplet.map(|droplet| Attachment { machine: droplet.id.to_string(), .. });
        let location = Location { region: address.region_slug.or_else(|| address.region.map(|region| region.slug)), zone: None };
        let observed = Self { ip: Some(address.ip), assigned: assigned.into_iter().collect(), .. };
        Ok(Observation { location, ..Observation::new(id, immutable, None, address.locked != Some(true), observed) })
    }

    async fn find_order(_: &Team, _: &Request<'_>, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { Ok(None) }

    async fn create(team: &Team, request: Request<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        let (path, body) = match (request.family, request.machine) {
            (AddressFamily::Ipv4, Some(machine)) => ("reserved_ips", json!({ "droplet_id": numeric(&machine.identity.id)? })),
            (AddressFamily::Ipv4, None) => ("reserved_ips", json!({ "region": team.region()? })),
            (AddressFamily::Ipv6(Some(range)), _) => return Err(PROVIDER.refuse(range.subnet, Refusal::Unsupported("a reserved IPv6 address belongs to a region and no subnet"))),
            (AddressFamily::Ipv6(None), _) => ("reserved_ipv6", json!({ "region_slug": team.region()? })),
        };
        team.post(&[path], body).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = match change {
            Change::Assign(place) | Change::Move { to: place, .. } => json!({ "type": "assign", "droplet_id": numeric(&place.machine.identity.id)? }),
            Change::Unassign(_) => json!({ "type": "unassign" }),
        };
        team.act::<Self>(&found.identity.id, body).await.map(Some)
    }
}
