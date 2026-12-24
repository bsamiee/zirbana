use core::net::IpAddr;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, ProviderError, Replay, Submission, Supplier};

use super::{Address, AddressFamily, Change, Request};
use crate::disks::Attachment;
use crate::machines::digitalocean::{Links, PROVIDER, RegionSlug, numeric};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Answer {
    #[serde(alias = "reserved_ipv6")]
    reserved_ip: Reserved,
    links: Option<Links>,
}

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

impl From<Reserved> for Observation<Address> {
    fn from(address: Reserved) -> Self {
        let id = address.ip.to_string();
        let immutable = address.since.or(address.project_id).map_or_else(|| id.clone(), |mark| format!("{id}@{mark}"));
        let assigned = address.droplet.map(|droplet| Attachment { machine: droplet.id.to_string(), interface: None });
        let location = Location { region: address.region_slug.or_else(|| address.region.map(|region| region.slug)), zone: None };
        let observed = Address { ip: Some(address.ip), assigned: assigned.into_iter().collect() };
        Self { location, ..Self::new(id, immutable, None, address.locked != Some(true), observed) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Address> for Team {
    fn list(&self) -> Discovery<'_, Address> {
        let families = ["reserved_ips", "reserved_ipv6"].map(|collection| self.client.rows::<Reserved>([collection], []));
        let [ipv4, ipv6] = families;
        ipv4.chain(ipv6).map_ok(Observation::from).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        let ip = id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the reserved IP"))?;
        Ok(self.client.find::<Answer>([collection(ip), id]).await?.map(|answer| answer.reserved_ip.into()))
    }

    fn replay(&self) -> Replay { Replay::Never }

    fn marks(&self) -> bool { false }

    async fn create(&self, request: Request<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        let (path, body) = match (request.family, request.machine) {
            (AddressFamily::Ipv4, Some(machine)) => ("reserved_ips", json!({ "droplet_id": numeric(&machine.identity.id)? })),
            (AddressFamily::Ipv4, None) => ("reserved_ips", json!({ "region": self.region()? })),
            (AddressFamily::Ipv6, _) => ("reserved_ipv6", json!({ "region_slug": self.region()? })),
        };
        let Answer { reserved_ip, links } = self.client.write(Method::POST, [path], &body).await?;
        Ok(Submission::new(reserved_ip.ip.to_string(), links.and_then(|links| links.action("assign_ip"))))
    }

    async fn apply(&self, found: &Observation<Address>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let ip = found.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, &found.identity.id))?;
        let body = match change {
            Change::Assign(place) | Change::Move { to: place, .. } => json!({ "type": "assign", "droplet_id": numeric(&place.machine.identity.id)? }),
            Change::Unassign(_) => json!({ "type": "unassign" }),
        };
        self.client.act([collection(ip), &found.identity.id, "actions"], &body).await.map(Some)
    }

    async fn delete(&self, found: &Observation<Address>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let ip = found.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, &found.identity.id))?;
        self.client.delete([collection(ip), &found.identity.id]).await.map(|()| None)
    }
}

const fn collection(address: IpAddr) -> &'static str {
    match address {
        IpAddr::V4(_) => "reserved_ips",
        IpAddr::V6(_) => "reserved_ipv6",
    }
}
