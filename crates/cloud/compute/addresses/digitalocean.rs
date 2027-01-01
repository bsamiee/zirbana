use core::net::IpAddr;

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, PROVIDER, Team};
use zirbana_accounts::{Guarantees, Kind, Location, Observation, Operation, Ownership, ProviderError, Scope, Submission};

use super::{Address, AddressFamily, Request};
use crate::attachments::{Attachment, Change};
use crate::machines::digitalocean::{RegionSlug, droplet_id};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct ReservedIp {
    ip: IpAddr,
    region: Option<RegionSlug>,
    region_slug: Option<String>,
    #[serde(rename = "reserved_at")]
    since: Option<String>,
    locked: Option<bool>,
    droplet: Option<Droplet>,
}

#[derive(Debug, Clone, Deserialize)]
struct Droplet {
    id: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Kind<Team> for Address {
    type Native = ReservedIp;

    const ENDPOINT: Endpoint = Endpoint { collections: &["reserved_ips", "reserved_ipv6"], .. };

    fn guarantees() -> Guarantees { Guarantees { ownership: Ownership::Unrecorded, .. } }

    fn observe(_: &Team, address: ReservedIp, (): &()) -> Result<Observation<Self>, ProviderError> {
        let id = address.ip.to_string();
        let immutable = address.since.map_or_else(|| id.clone(), |since| format!("{id}@{since}"));
        let attached = address.droplet.map(|droplet| Attachment { machine: droplet.id.to_string(), .. });
        let location = Location { region: address.region_slug.or_else(|| address.region.map(|region| region.slug)), zone: None };
        let observed = Self { ip: Some(address.ip), attached: attached.into_iter().collect(), .. };
        Ok(Observation { location, ..Observation::new(id, immutable, None, (address.locked != Some(true)).into(), observed) })
    }

    fn check(team: &Team, request: &Request<'_>) -> Result<(), ProviderError> { reservation(team, request).map(drop) }

    async fn create(team: &Team, request: Self::Request<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        let (collection, body) = reservation(team, &request)?;
        team.post(&[collection], body).await
    }

    async fn apply(team: &Team, address: &Observation<Self>, change: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let body = match change {
            Change::Attach { to, .. } => json!({ "type": "assign", "droplet_id": droplet_id(&to.machine.identity.id)? }),
            Change::Detach { .. } => json!({ "type": "unassign" }),
        };
        team.act(<Self as Kind<Team>>::ENDPOINT.at(&address.identity.id), body).await
    }
}

fn reservation(team: &Team, request: &Request<'_>) -> Result<(&'static str, Value), ProviderError> {
    request.check_regional(PROVIDER)?;
    Ok(match (request.family, request.machine) {
        (AddressFamily::Ipv4, Some(machine)) => ("reserved_ips", json!({ "droplet_id": droplet_id(&machine.identity.id)? })),
        (AddressFamily::Ipv4, None) => ("reserved_ips", json!({ "region": team.region()? })),
        (AddressFamily::Ipv6(_), _) => ("reserved_ipv6", json!({ "region_slug": team.region()? })),
    })
}
