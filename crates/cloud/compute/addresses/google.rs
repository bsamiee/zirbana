use core::{future::ready, net::IpAddr};

use futures::future::{OptionFuture, join};
use futures::{TryStreamExt, stream::BoxStream};
use google_cloud_compute_v1::model::address::{IpVersion, Ipv6EndpointType, NetworkTier};
use google_cloud_compute_v1::model::network_interface::StackType;
use google_cloud_compute_v1::model::{self, AccessConfig, NetworkInterface, access_config, instances};
use uuid::Uuid;
use zirbana_accounts::google::compute_engine::{Native, Path, resource_path};
use zirbana_accounts::google::{Mutation, PROVIDER, Project};
use zirbana_accounts::{Kind, Lookup, Mutations, Observation, Operation, ProviderError, Refusal, Scope, Submission};

use super::{Address, AddressFamily, Endpoint, Request, SubnetRange, require_interface};
use crate::attachments::{Attachment, Change, Placement};
use crate::machines::Machine;
use crate::machines::google::{EXTERNAL_IPV6, Instances};

// --- [TYPES] ---------------------------------------------------------------------------

struct Card<'place> {
    project: &'place Project,
    instance: Path<'place>,
    name: &'place str,
    ip: IpAddr,
    native: NetworkInterface,
}

impl<'place> Card<'place> {
    fn of(project: &'place Project, instance: Path<'place>, native: model::Instance, name: &'place str, ip: IpAddr) -> Result<Self, ProviderError> {
        let card = native.network_interfaces.into_iter().find(|card| card.name.as_deref() == Some(name));
        card.map(|native| Self { project, instance, name, ip, native }).ok_or_else(|| ProviderError::incomplete(PROVIDER, instance.name))
    }

    async fn read(project: &'place Project, machine: &'place Observation<Machine>, name: &'place str, ip: IpAddr) -> Result<Self, ProviderError> {
        Self::of(project, model::Instance::at(project, machine)?, Machine::current(project, machine).await?, name, ip)
    }

    fn config(&self) -> Option<&AccessConfig> { if self.ip.is_ipv4() { self.native.access_configs.first() } else { self.native.ipv_6_access_configs.first() } }
    fn is_assigned(&self) -> bool { self.config().and_then(external) == Some(self.ip) }

    async fn exchange(&self, reserved: Option<model::Address>) -> Result<Operation, ProviderError> {
        let (zone, machine) = (self.instance.place.name(), self.instance.name);
        let config = |reserved: &model::Address| AccessConfig::new().set_or_clear_network_tier(reserved.network_tier.as_ref().and_then(NetworkTier::name).map(access_config::NetworkTier::from));
        match (self.ip, reserved) {
            (IpAddr::V4(_), Some(reserved)) => {
                let body = config(&reserved).set_type(access_config::Type::OneToOneNat).set_or_clear_nat_ip(reserved.address);
                instances::AddAccessConfigRequest::new().set_zone(zone).set_instance(machine).set_network_interface(self.name).set_body(body).submit(self.project).await
            }
            (IpAddr::V4(_), None) => {
                let name = self.config().and_then(|config| config.name.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, machine))?;
                instances::DeleteAccessConfigRequest::new().set_zone(zone).set_instance(machine).set_network_interface(self.name).set_access_config(name).submit(self.project).await
            }
            (IpAddr::V6(_), None) if self.native.stack_type == Some(StackType::Ipv6Only) =>
                Err(PROVIDER.refuse(machine, Refusal::Unsupported("a network interface with IPv6 alone keeps its address as long as the machine exists"))),
            (IpAddr::V6(_), reserved) => {
                let stack = reserved.as_ref().map_or(StackType::Ipv4Only, |_| StackType::Ipv4Ipv6);
                let range = reserved.map(|reserved| {
                    let range = config(&reserved).set_type(access_config::Type::DirectIpv6).set_name(EXTERNAL_IPV6).set_or_clear_external_ipv_6(reserved.address);
                    range.set_or_clear_external_ipv_6_prefix_length(reserved.prefix_length)
                });
                let body = NetworkInterface::new().set_stack_type(stack).set_ipv_6_access_configs(range).set_or_clear_fingerprint(self.native.fingerprint.clone());
                instances::UpdateNetworkInterfaceRequest::new().set_zone(zone).set_instance(machine).set_network_interface(self.name).set_body(body).submit(self.project).await
            }
        }
    }

    async fn reserved(&self, address: &Observation<Address>, machine: &Observation<Machine>) -> Result<model::Address, ProviderError> {
        let id = &address.identity.id;
        let is_near = address.location.region.is_some() && address.location.region == machine.location.region;
        is_near.ok_or_else(|| PROVIDER.refuse(id, "a machine takes a regional address of its own region"))?;
        let rival = OptionFuture::from(self.config().and_then(external).map(async |ip| {
            let is_behind = |native: &model::Address| native.address.as_deref().and_then(|address| address.parse::<IpAddr>().ok()) == Some(ip);
            <Address as Kind<Project>>::rows(self.project, None).try_filter(|native| ready(is_behind(native))).try_next().await
        }));
        let (reserved, rival) = join(Address::current(self.project, address), rival).await;
        let (reserved, rival) = (reserved?, rival.transpose()?.flatten());
        let occupied = "its network interface holds another reserved address, which must be unassigned first";
        rival.is_none().ok_or_else(|| PROVIDER.refuse(self.instance.name, Refusal::State(occupied)))?;
        let [range, joined] = [&reserved.subnetwork, &self.native.subnetwork].map(|link| link.as_deref().map(resource_path));
        let is_fit = self.ip.is_ipv4() || range == joined && reserved.ipv_6_endpoint_type != Some(Ipv6EndpointType::Netlb);
        is_fit.ok_or_else(|| PROVIDER.refuse(id, "a machine takes an IPv6 range reserved for machines in the subnet of its network interface"))?;
        Ok(reserved)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Kind<Project> for Address {
    type Native = model::Address;
    type Related = Instances;

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<model::Address, ProviderError>> {
        model::Address::list(project, Some("addressType = \"EXTERNAL\"".to_owned()))
    }

    async fn related(project: &Project, addresses: &[model::Address]) -> Result<Instances, ProviderError> {
        Instances::read(project, addresses.iter().flat_map(|address| &address.users).cloned().collect()).await
    }

    fn observe(project: &Project, native: model::Address, instances: &Instances) -> Result<Observation<Self>, ProviderError> {
        let ip = native.address.as_deref().map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the reserved address"))?;
        let interface = |instance: &model::Instance| {
            let is_reached = |card: &NetworkInterface| card.access_configs.iter().chain(&card.ipv_6_access_configs).any(|config| ip.is_some() && external(config) == ip);
            instance.network_interfaces.iter().find(|card| is_reached(card))?.name.clone()
        };
        let attached = instances.attachments(project, &native.users).map(|(attachment, instance)| Attachment { interface: instance.and_then(interface), ..attachment });
        native.observation(native.condition(), Self { ip, attached: attached.collect(), .. })
    }

    fn check(project: &Project, request: &Request<'_>) -> Result<(), ProviderError> {
        project.region().and((request.family != AddressFamily::Ipv6(None) || request.machine.is_some()).ok_or_else(unplaced))
    }

    async fn create(project: &Project, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let ranged = |subnet: &str, endpoint: Ipv6EndpointType| model::Address::new().set_ip_version(IpVersion::Ipv6).set_subnetwork(subnet).set_ipv_6_endpoint_type(endpoint);
        let address = match (request.family, request.machine) {
            (AddressFamily::Ipv6(Some(SubnetRange { subnet, endpoint: Endpoint::Machine })), _) => ranged(subnet, Ipv6EndpointType::Vm),
            (AddressFamily::Ipv6(Some(SubnetRange { subnet, endpoint: Endpoint::LoadBalancer })), _) => ranged(subnet, Ipv6EndpointType::Netlb),
            (AddressFamily::Ipv6(None), machine) => {
                let machine = machine.ok_or_else(unplaced)?;
                let instance = Machine::current(project, machine).await?;
                let subnet = instance.network_interfaces.first().and_then(|card| card.subnetwork.as_deref());
                ranged(subnet.ok_or_else(|| ProviderError::incomplete(PROVIDER, &machine.identity.id))?, Ipv6EndpointType::Vm)
            }
            (AddressFamily::Ipv4, _) => model::Address::new().set_ip_version(IpVersion::Ipv4),
        };
        project.insert::<Self, _>(&request, owner, address).await
    }

    async fn apply(project: &Project, address: &Observation<Self>, change: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let ip = address.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, &address.identity.id))?;
        let attached = address.observed.attached.first();
        let Change::Attach { to, .. } = change else { return Mutations::new().then(attached.map(|held| unassign(project, address, held, ip))).await };
        let (machine, interface) = (to.machine, require_interface(to, PROVIDER)?);
        if let Some(former) = attached.filter(|held| !held.is_at(&Placement { interface: Some(interface), ..*to }.into())) {
            return unassign(project, address, former, ip).await;
        }
        let card = Card::read(project, machine, interface, ip).await?;
        if card.is_assigned() {
            return Ok(Operation::default());
        }
        let reserved = card.reserved(address, machine).await?;
        let vacated = card.config().map(async |_| project.finish(&card.exchange(None).await?, "free the network interface", project.limits().step).await);
        let assigned = async { Card::read(project, machine, interface, ip).await?.exchange(Some(reserved)).await };
        Mutations::new().then(vacated).then([assigned]).await
    }
}

fn unplaced() -> ProviderError { PROVIDER.refuse("an external IPv6 range", Refusal::Invalid("it needs a subnet and an endpoint type, or the machine it is for")) }

async fn unassign(project: &Project, address: &Observation<Address>, attachment: &Attachment, ip: IpAddr) -> Result<Operation, ProviderError> {
    let interface = attachment.interface.as_deref().ok_or_else(|| PROVIDER.refuse(&address.identity.id, Refusal::Unsupported("no network interface of a machine holds it")))?;
    let path = model::Instance::path(project, &attachment.location, &attachment.machine)?;
    let card = model::Instance::read(project, path).await?.map(|native| Card::of(project, path, native, interface, ip)).transpose()?;
    match card.filter(Card::is_assigned) {
        Some(card) => card.exchange(None).await,
        None => Ok(Operation::default()),
    }
}

fn external(config: &AccessConfig) -> Option<IpAddr> { [&config.nat_ip, &config.external_ipv_6].into_iter().flatten().find_map(|address| address.parse().ok()) }
