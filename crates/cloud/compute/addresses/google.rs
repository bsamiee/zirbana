use core::net::Ipv4Addr;

use google_cloud_compute_v1::model::{AccessConfig, Instance, access_config, address};
use google_cloud_compute_v1::{client, model};
use google_cloud_gax::options::RequestOptionsBuilder;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::google::{Client, Location, Operation, optional};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Address, AddressFamily};
use crate::disks::google::{attachments, found_as, recovered, resource_name};
use crate::machines::MachineIdentity;
use crate::machines::google::{OWNER_LABEL, Zone, instances, labelled_owner, numeric, owned, region, submitted, submitted_in};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Addresses {
    client: Client,
    zone: Zone,
}

impl Addresses {
    #[must_use]
    pub const fn new(client: Client, zone: Zone) -> Self { Self { client, zone } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Address>>, ProviderError> {
        let region = region(&self.client, &self.zone).await?;
        let client = addresses(&self.client).await?;
        let get = async |name: &str| optional(client.get().set_project(&self.zone.project).set_region(&region).set_address(name).send().await, "observe the Compute Engine address");
        let found = lookup
            .resolve(
                async |name| get(name).await,
                async |owner| {
                    let name = resource_name(owner);
                    recovered(get(&name).await?, &name, owner, |address| (address.name.as_deref(), labelled_owner(&address.labels)))
                },
            )
            .await?;
        let Some(held) = found else { return Ok(None) };
        let ip = held.address.as_deref().map(str::parse).transpose().map_err(ProviderError::sdk(Provider::Google, "decode the public address"))?;
        let assigned = attachments(&self.client, &self.zone, &held.users, |instance| interface_of(instance, held.address.as_deref()?)).await?;
        let ready = matches!(held.status, Some(address::Status::Reserved | address::Status::InUse));
        found_as(held.name, held.id, labelled_owner(&held.labels), ready, Address { ip, assigned }).map(Some)
    }

    pub(crate) async fn create(&self, family: AddressFamily, owner: Uuid) -> Result<Submitted, ProviderError> {
        (family == AddressFamily::Ipv4)
            .ok_or_else(|| ProviderError::configuration(Provider::Google, "an external address", "a Compute Engine external IPv6 range needs a subnet and an endpoint type"))?;
        let region = region(&self.client, &self.zone).await?;
        let name = resource_name(owner);
        let body = model::Address::new().set_name(&name).set_address_type(address::AddressType::External).set_ip_version(address::IpVersion::Ipv4).set_labels([(OWNER_LABEL, owner.to_string())]);
        let answer = addresses(&self.client)
            .await?
            .insert()
            .set_project(&self.zone.project)
            .set_region(&region)
            .set_request_id(owner.to_string())
            .with_idempotency(true)
            .set_body(body)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "reserve the Compute Engine address"))
            .map_err(ProviderError::mutation)?;
        submitted(&self.zone.project, Location::Region(region), &name, None, owner, answer)
    }

    pub(crate) async fn assign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, request: Uuid) -> Result<Submitted, ProviderError> {
        let error = ProviderError::sdk(Provider::Google, "assign the Compute Engine address");
        let held = self.identified(address).await?;
        let ip = ipv4(&held)?;
        matches!(held.address_type, None | Some(address::AddressType::External)).ok_or_else(|| error(format!("{ip} is not an external address")))?;
        let client = instances(&self.client).await?;
        let current = owned(&client, &self.zone, machine).await?;
        let interface = match (interface, current.network_interfaces.as_slice()) {
            (Some(requested), interfaces) => interfaces.iter().find(|candidate| candidate.name.as_deref() == Some(requested)),
            (None, [single]) => Some(single),
            (None, _) => None,
        }
        .ok_or_else(|| ProviderError::configuration(Provider::Google, machine.id, "select the destination network interface"))?;
        match interface.access_configs.as_slice() {
            [config] if config.nat_ip.as_deref() == Some(ip.as_str()) => Ok(Submitted::new(&address.id, None)),
            [] if held.users.is_empty() && matches!(held.status, None | Some(address::Status::Reserved)) => {
                let config = AccessConfig::new()
                    .set_type(access_config::Type::OneToOneNat)
                    .set_nat_ip(ip)
                    .set_or_clear_network_tier(held.network_tier.as_ref().and_then(address::NetworkTier::name).map(access_config::NetworkTier::from));
                let answer = client
                    .add_access_config()
                    .set_project(&self.zone.project)
                    .set_zone(&self.zone.name)
                    .set_instance(machine.id)
                    .set_network_interface(interface.name.as_deref().unwrap_or_default())
                    .set_request_id(request.to_string())
                    .with_idempotency(true)
                    .set_body(config)
                    .send()
                    .await
                    .map_err(ProviderError::sdk(Provider::Google, "assign the Compute Engine address"))
                    .map_err(ProviderError::mutation)?;
                submitted_in(&self.zone, &address.id, current.id, request, answer)
            }
            _ => Err(error(format!("{} or {ip} already has a different association or is not reserved", machine.id))),
        }
    }

    pub(crate) async fn unassign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, request: Uuid) -> Result<Submitted, ProviderError> {
        let error = ProviderError::sdk(Provider::Google, "unassign the Compute Engine address");
        let held = self.identified(address).await?;
        let ip = ipv4(&held)?;
        let client = instances(&self.client).await?;
        let current = owned(&client, &self.zone, machine).await?;
        let selected = current
            .network_interfaces
            .iter()
            .flat_map(|candidate| candidate.access_configs.iter().filter(|config| config.nat_ip.as_deref() == Some(ip.as_str())).map(move |config| (candidate, config)))
            .at_most_one()
            .map_err(|_| error(format!("{ip} appears at multiple interfaces of {}", machine.id)))?;
        let Some((assigned, config)) = selected else {
            return held
                .users
                .iter()
                .all(|user| current.self_link.as_deref().is_some_and(|link| self.zone.path(user) == self.zone.path(link)))
                .then(|| Submitted::new(&address.id, None))
                .ok_or_else(|| error(format!("{ip} is still associated with another resource")));
        };
        let (network_interface, access_config) = assigned
            .name
            .as_deref()
            .filter(|&name| interface.is_none_or(|expected| expected == name))
            .zip(config.name.as_deref())
            .ok_or_else(|| error(format!("{} has {ip} on a different interface or omitted its access configuration name", machine.id)))?;
        let answer = client
            .delete_access_config()
            .set_project(&self.zone.project)
            .set_zone(&self.zone.name)
            .set_instance(machine.id)
            .set_network_interface(network_interface)
            .set_access_config(access_config)
            .set_request_id(request.to_string())
            .with_idempotency(true)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "unassign the Compute Engine address"))
            .map_err(ProviderError::mutation)?;
        submitted_in(&self.zone, &address.id, current.id, request, answer)
    }

    pub(crate) async fn delete(&self, address: &Identity, _owner: Uuid, request: Uuid) -> Result<Submitted, ProviderError> {
        let region = region(&self.client, &self.zone).await?;
        let answer = addresses(&self.client)
            .await?
            .delete()
            .set_project(&self.zone.project)
            .set_region(&region)
            .set_address(&address.id)
            .set_request_id(request.to_string())
            .with_idempotency(true)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "release the Compute Engine address"))
            .map_err(ProviderError::mutation)?;
        submitted(&self.zone.project, Location::Region(region), &address.id, Some(numeric(&address.immutable)?), request, answer)
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Progress::from_operation(operation.is_finished(&self.client).await) }

    async fn identified(&self, address: &Identity) -> Result<model::Address, ProviderError> {
        let region = region(&self.client, &self.zone).await?;
        let found = addresses(&self.client)
            .await?
            .get()
            .set_project(&self.zone.project)
            .set_region(&region)
            .set_address(&address.id)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "read the regional public address"))?;
        (found.id == Some(numeric(&address.immutable)?) && found.name.as_deref() == Some(address.id.as_str()))
            .then_some(found)
            .ok_or_else(|| ProviderError::configuration(Provider::Google, &address.id, "the address no longer has the recorded identity"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn addresses(client: &Client) -> Result<client::Addresses, ProviderError> { client.open(async |credentials| client::Addresses::builder().with_credentials(credentials).build().await).await }

fn interface_of<'instance>(instance: &'instance Instance, ip: &str) -> Option<&'instance str> {
    instance
        .network_interfaces
        .iter()
        .find(|interface| interface.access_configs.iter().chain(&interface.ipv_6_access_configs).any(|config| config.nat_ip.as_deref() == Some(ip) || config.external_ipv_6.as_deref() == Some(ip)))?
        .name
        .as_deref()
}

fn ipv4(address: &model::Address) -> Result<String, ProviderError> {
    address
        .address
        .as_deref()
        .and_then(|ip| ip.parse::<Ipv4Addr>().ok())
        .map(|ip| ip.to_string())
        .ok_or_else(|| ProviderError::sdk(Provider::Google, "read the reserved Compute Engine IPv4 address")(address.name.as_deref().unwrap_or("unnamed address").to_owned()))
}
