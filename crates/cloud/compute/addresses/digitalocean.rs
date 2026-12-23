use core::net::IpAddr;

use async_trait::async_trait;
use jiff::Timestamp;
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};

use super::{Address, AddressFamily, AddressProvider};
use crate::disks::Attachment;
use crate::machines::Instance;
use crate::machines::digitalocean::{Links, PROVIDER, Region, RegionSlug, refused};
use crate::resource::{Lookup, Observation, Submission};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Answer {
    #[serde(alias = "reserved_ipv6")]
    reserved_ip: ReservedAddressIp,
    links: Option<Links>,
}

#[derive(Deserialize)]
struct ReservedAddressIp {
    ip: IpAddr,
    region: Option<RegionSlug>,
    region_slug: Option<String>,
    reserved_at: Option<Timestamp>,
    locked: Option<bool>,
    droplet: Option<Assignee>,
}

#[derive(Deserialize)]
struct Assignee {
    id: u64,
}

impl ReservedAddressIp {
    fn describe(self) -> Observation<Address> {
        let id = self.ip.to_string();
        let reserved = self.reserved_at.filter(|_| self.ip.is_ipv6());
        let immutable = reserved.map_or_else(|| id.clone(), |reserved| format!("{id}@{reserved}"));
        let assigned = self.droplet.map(|droplet| Attachment { machine: droplet.id.to_string(), interface: None });
        let address = Address { ip: Some(self.ip), assigned: assigned.into_iter().collect(), release_supported: reserved.is_some() };
        Observation::new(id, immutable, None, self.locked != Some(true), address)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl AddressProvider for Region {
    fn marks_owners(&self) -> bool { false }

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        let ip = id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the reserved IP"))?;
        let found = self.client.find::<Answer>([collection(ip), id]).await?.map(|answer| answer.reserved_ip);
        found
            .map(|address| {
                let region = address.region_slug.as_deref().or_else(|| address.region.as_ref().map(|region| region.slug.as_str()));
                (address.ip == ip && self.slug.as_deref().is_none_or(|expected| region == Some(expected))).ok_or_else(|| refused(id, "the reserved IP has another address or region"))?;
                Ok(address.describe())
            })
            .transpose()
    }

    async fn create(&self, family: AddressFamily, machine: Option<&Observation<Instance>>, _: Uuid) -> Result<Submission, ProviderError> {
        let (path, body) = match (family, machine) {
            (AddressFamily::Ipv4, Some(machine)) => {
                let droplet = &machine.identity.id;
                ("reserved_ips", json!({ "droplet_id": droplet.parse::<u64>().map_err(ProviderError::sdk(PROVIDER, "decode the Droplet ID"))? }))
            }
            (AddressFamily::Ipv4, None) => ("reserved_ips", json!({ "region": self.slug()? })),
            (AddressFamily::Ipv6, _) => ("reserved_ipv6", json!({ "region_slug": self.slug()? })),
        };
        let Answer { reserved_ip, links } = self.client.write(Method::POST, [path], &body).await?;
        Ok(Submission::new(reserved_ip.ip.to_string(), links.and_then(|links| links.action("assign_ip"))))
    }

    async fn assign(&self, address: &Observation<Address>, machine: &Observation<Instance>, _: Option<&str>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let droplet = machine.identity.id.parse::<u64>().map_err(ProviderError::sdk(PROVIDER, "decode the Droplet ID"))?;
        self.act(address, &json!({ "type": "assign", "droplet_id": droplet })).await
    }

    async fn unassign(&self, address: &Observation<Address>, _: &Observation<Instance>, _: &Attachment, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.act(address, &json!({ "type": "unassign" })).await
    }

    async fn delete(&self, address: &Observation<Address>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &address.identity.id;
        let ip = address.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        (ip.is_ipv6() && address.identity.immutable != *id).ok_or_else(|| refused(id, "DigitalOcean exposes no reservation timestamp for this address"))?;
        self.client.delete([collection(ip), id]).await?;
        Ok(None)
    }
}

impl Region {
    async fn act(&self, address: &Observation<Address>, body: &serde_json::Value) -> Result<Option<Operation>, ProviderError> {
        let ip = address.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, &address.identity.id))?;
        self.client.act([collection(ip), &address.identity.id, "actions"], body).await.map(Some)
    }
}

const fn collection(address: IpAddr) -> &'static str {
    match address {
        IpAddr::V4(_) => "reserved_ips",
        IpAddr::V6(_) => "reserved_ipv6",
    }
}
