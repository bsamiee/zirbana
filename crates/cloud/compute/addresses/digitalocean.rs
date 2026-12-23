use core::net::IpAddr;

use async_trait::async_trait;
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};

use super::{Address, AddressFamily, AddressProvider};
use crate::disks::Attachment;
use crate::machines::Instance;
use crate::machines::digitalocean::{Links, PROVIDER, Region, RegionSlug, refused, tagged_owner, unique};
use crate::resource::{Lookup, Observation, Submission};

// --- [VALUES] --------------------------------------------------------------------------

const ADDRESS_TAG: &str = "address:";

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
    locked: Option<bool>,
    droplet: Option<Assignee>,
}

#[derive(Deserialize)]
struct Assignee {
    id: u64,
    #[serde(default)]
    tags: Vec<String>,
}

impl ReservedAddressIp {
    fn owner(&self) -> Option<Uuid> { tagged_owner(&self.droplet.as_ref()?.tags, ADDRESS_TAG) }

    fn describe(self) -> Observation<Address> {
        let id = self.ip.to_string();
        let owner = self.owner();
        let assigned = self.droplet.map(|droplet| Attachment { machine: droplet.id.to_string(), interface: None });
        Observation::new(id.clone(), id, owner, self.locked != Some(true), Address { ip: Some(self.ip), assigned: assigned.into_iter().collect() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl AddressProvider for Region {
    fn marks_owners(&self) -> bool { false }

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> {
        #[derive(Deserialize)]
        struct ReservedAddress {
            reserved_ips: Vec<ReservedAddressIp>,
        }

        let found = match lookup {
            Lookup::Id(id) => {
                let ip = id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the reserved IP"))?;
                self.client.find::<Answer>([collection(ip), id]).await?.map(|answer| answer.reserved_ip)
            }
            Lookup::Owner(owner) => {
                let reserved = self.client.list(["reserved_ips"], [], |page: ReservedAddress| page.reserved_ips).await?;
                unique(reserved.into_iter().filter(|address| address.owner() == Some(owner)), lookup)?
            }
        };
        let region = found.as_ref().and_then(|address| address.region_slug.as_deref().or_else(|| address.region.as_ref().map(|region| region.slug.as_str())));
        let is_foreign = region.zip(self.slug.as_deref()).is_some_and(|(actual, expected)| actual != expected);
        (!is_foreign).then(|| found.map(ReservedAddressIp::describe)).ok_or_else(|| refused(lookup, "the reserved IP is in another region"))
    }

    async fn create(&self, family: AddressFamily, machine: Option<&Observation<Instance>>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (path, body) = match (family, machine) {
            (AddressFamily::Ipv4, Some(machine)) => {
                let droplet = &machine.identity.id;
                self.client.tag(&format!("{ADDRESS_TAG}{owner}"), "droplet", [droplet.as_str()]).await?;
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

    async fn unassign(&self, address: &Observation<Address>, _: &Attachment, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        if let Some(owner) = address.owner {
            self.client.delete(["tags", &format!("{ADDRESS_TAG}{owner}")]).await?;
        }
        self.act(address, &json!({ "type": "unassign" })).await
    }

    async fn delete(&self, address: &Observation<Address>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let ip = address.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, &address.identity.id))?;
        self.client.delete([collection(ip), &address.identity.id]).await.map(|()| None)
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
