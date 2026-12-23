use core::net::IpAddr;
use core::num::NonZero;

use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{ActionId, Client, omitted};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Address, AddressFamily};
use crate::disks::Attachment;
use crate::disks::digitalocean::Region;
use crate::machines::MachineIdentity;
use crate::machines::digitalocean::{Links, assign_tag, droplet_id, existing, owner_tag, owns, start_action, tagged_owner};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [VALUES] --------------------------------------------------------------------------

const ADDRESS_TAG: &str = "address:";
const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Addresses {
    client: Client,
    region: Option<String>,
}

impl Addresses {
    #[must_use]
    pub const fn new(client: Client, region: Option<String>) -> Self { Self { client, region } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Address>>, ProviderError> {
        let found = match lookup {
            Lookup::Id(id) => self.find(id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the reserved IP"))?).await?,
            Lookup::Owner(owner) => self.recover(owner).await?,
        };
        Ok(found.map(|found| {
            let owner = found.owner();
            let assigned = found.assigned_to().map(|droplet| Attachment { machine: droplet.to_string(), interface: None });
            let address = found.ip.to_string();
            Found::new(&address, &address, owner, found.locked != Some(true), Address { ip: Some(found.ip), assigned: assigned.into_iter().collect() })
        }))
    }

    pub(crate) async fn create(&self, family: AddressFamily, machine: Option<MachineIdentity<'_>>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let region = self.region.as_deref().ok_or_else(|| ProviderError::configuration(PROVIDER, "a reserved IP", "the machine has no selected region"))?;
        let (path, body) = match (family, machine) {
            (AddressFamily::Ipv4, Some(machine)) => {
                let id = droplet_id(machine)?;
                owns(&existing(&self.client, id).await?, &owner_tag(machine.owner(PROVIDER)?))?;
                assign_tag(&self.client, &format!("{ADDRESS_TAG}{owner}"), "droplet", id).await?;
                ("reserved_ips", serde_json::json!({ "droplet_id": id }))
            }
            (AddressFamily::Ipv4, None) => ("reserved_ips", serde_json::json!({ "region": region })),
            (AddressFamily::Ipv6, _) => ("reserved_ipv6", serde_json::json!({ "region_slug": region })),
        };
        let found = self.client.write::<Answer>(Method::POST, [path], &body).await?;
        let ip = found.reserved_ip.ip;
        let action = found.links.and_then(|links| links.action("assign_ip"));
        (address_path(ip) == path).then(|| Submitted::new(ip.to_string(), action)).ok_or_else(|| omitted("reserve an address", "an address of the requested family").unconfirmed())
    }

    pub(crate) async fn assign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, _request: Uuid) -> Result<Submitted, ProviderError> {
        interface.is_none().ok_or_else(|| ProviderError::configuration(PROVIDER, &address.id, "DigitalOcean assigns reserved IPs to a Droplet"))?;
        let (found, droplet_id) = (self.existing(address).await?, droplet_id(machine)?);
        match found.assigned_to() {
            None => self.start(&found, address, Assignment::Assign { droplet_id }).await,
            Some(held) if held == droplet_id => Ok(Submitted::unchanged(&address.id)),
            Some(_) => Err(ProviderError::configuration(PROVIDER, &address.id, "the reserved IP is assigned to another Droplet")),
        }
    }

    pub(crate) async fn unassign(&self, address: &Identity, machine: MachineIdentity<'_>, _interface: Option<&str>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let (found, droplet_id) = (self.existing(address).await?, droplet_id(machine)?);
        match found.assigned_to() {
            None => Ok(Submitted::unchanged(&address.id)),
            Some(held) if held == droplet_id => {
                if let Some(owner) = found.owner() {
                    self.client.delete(["tags", &format!("{ADDRESS_TAG}{owner}")]).await?;
                }
                self.start(&found, address, Assignment::Unassign).await
            }
            Some(_) => Err(ProviderError::configuration(PROVIDER, &address.id, "the reserved IP is no longer assigned to the recorded Droplet")),
        }
    }

    pub(crate) async fn delete(&self, address: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        let ip = self.existing(address).await?.ip;
        self.client.delete([address_path(ip), &address.id]).await.map(|()| Submitted::unchanged(&address.id))
    }

    pub(crate) async fn status(&self, action: &ActionId) -> Result<Progress, ProviderError> { self.client.action(*action).await }

    async fn start(&self, found: &ReservedIp, address: &Identity, assignment: Assignment) -> Result<Submitted, ProviderError> {
        let action = start_action(&self.client, &[address_path(found.ip), &found.ip.to_string(), "actions"], &assignment).await?;
        Ok(Submitted::new(&address.id, Some(action)))
    }

    async fn recover(&self, owner: Uuid) -> Result<Option<ReservedIp>, ProviderError> {
        #[derive(Deserialize)]
        struct Reserved {
            reserved_ips: Vec<ReservedIp>,
        }

        let reserved = self.client.list(["reserved_ips"], [], |page: Reserved| page.reserved_ips).await?;
        let marked = reserved.into_iter().filter(|address| address.owner() == Some(owner));
        marked.at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, format_args!("the reserved IP of {owner}")))
    }

    async fn existing(&self, address: &Identity) -> Result<ReservedIp, ProviderError> {
        let decode = |id: &str| id.parse::<IpAddr>().map_err(ProviderError::sdk(PROVIDER, "decode the reserved IP"));
        let ip = decode(&address.id)?;
        (ip == decode(&address.immutable)?).ok_or_else(|| ProviderError::configuration(PROVIDER, ip, "the reserved IP differs from its recorded identity"))?;
        self.find(ip).await?.ok_or_else(|| ProviderError::configuration(PROVIDER, ip, "the reserved IP does not exist"))
    }

    async fn find(&self, ip: IpAddr) -> Result<Option<ReservedIp>, ProviderError> {
        let found = self.client.find::<Answer>([address_path(ip), &ip.to_string()]).await?.map(|answer| answer.reserved_ip);
        found
            .map(|address| {
                (address.ip == ip).ok_or_else(|| omitted("observe the reserved address", ip))?;
                self.region
                    .as_deref()
                    .is_none_or(|region| address.region() == Some(region))
                    .then_some(address)
                    .ok_or_else(|| ProviderError::configuration(PROVIDER, ip, "the reserved IP is in another region"))
            })
            .transpose()
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Assignment {
    Assign { droplet_id: NonZero<u64> },
    Unassign,
}

#[derive(Deserialize)]
struct Answer {
    #[serde(alias = "reserved_ipv6")]
    reserved_ip: ReservedIp,
    links: Option<Links>,
}

#[derive(Deserialize)]
struct ReservedIp {
    pub ip: IpAddr,
    region: Option<Region>,
    region_slug: Option<String>,
    locked: Option<bool>,
    droplet: Option<Assignee>,
}

#[derive(Deserialize)]
struct Assignee {
    id: NonZero<u64>,
    #[serde(default)]
    tags: Vec<String>,
}

impl ReservedIp {
    fn region(&self) -> Option<&str> { self.region_slug.as_deref().or_else(|| self.region.as_ref().map(|region| region.slug.as_str())) }

    fn owner(&self) -> Option<Uuid> { tagged_owner(&self.droplet.as_ref()?.tags, ADDRESS_TAG) }

    fn assigned_to(&self) -> Option<NonZero<u64>> { self.droplet.as_ref().map(|droplet| droplet.id) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn address_path(address: IpAddr) -> &'static str {
    match address {
        IpAddr::V4(_) => "reserved_ips",
        IpAddr::V6(_) => "reserved_ipv6",
    }
}
