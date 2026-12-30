use core::{future::ready, net::IpAddr};

use async_trait::async_trait;
use futures::{TryStreamExt, future::join, stream::BoxStream};
use google_cloud_compute_v1::model::address::{IpVersion, Ipv6EndpointType};
use google_cloud_compute_v1::model::network_interface::StackType;
use google_cloud_compute_v1::model::{self, AccessConfig, NetworkInterface, access_config, address, instances};
use uuid::Uuid;
use zirbana_accounts::google::compute_engine::{NAME_PREFIX, Native, current, resource_path, zone_of};
use zirbana_accounts::google::{Mutation, Project};
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Kind, Lookup, MutationBatch, Observation, Operation, Ownership, ProviderError, Refusal, Scope, Submission, observed_with};

use super::{Address, AddressFamily, Change, Endpoint, Request, SubnetRange, require_interface};
use crate::attachments::Attachment;
use crate::machines::Machine;
use crate::machines::google::{AttachedInstance, EXTERNAL_IPV6, Instances, PROVIDER};

// --- [TYPES] ---------------------------------------------------------------------------

struct Assignment<'place> {
    project: &'place Project,
    zone: &'place str,
    machine: &'place Observation<Machine>,
    interface: &'place str,
    ip: IpAddr,
}

impl Assignment<'_> {
    async fn read(&self) -> Result<NetworkInterface, ProviderError> {
        let (_, instance) = current::<model::Instance, _>(self.project, self.machine).await?;
        instance.network_interfaces.into_iter().find(|interface| interface.name.as_deref() == Some(self.interface)).ok_or_else(|| ProviderError::incomplete(PROVIDER, &self.machine.identity.id))
    }

    async fn update(&self, current: &NetworkInterface, body: NetworkInterface) -> Result<Operation, ProviderError> {
        let call = instances::UpdateNetworkInterfaceRequest::new().set_zone(self.zone).set_instance(&self.machine.identity.id).set_network_interface(self.interface);
        call.set_body(body.set_or_clear_fingerprint(current.fingerprint.clone())).submit(self.project).await
    }

    async fn assign(&self, reserved: model::Address) -> Result<Option<Operation>, ProviderError> {
        let tier = reserved.network_tier.as_ref().and_then(address::NetworkTier::name).map(access_config::NetworkTier::from);
        let config = AccessConfig::new().set_or_clear_network_tier(tier);
        match self.ip {
            IpAddr::V4(_) => {
                let call = instances::AddAccessConfigRequest::new().set_zone(self.zone).set_instance(&self.machine.identity.id).set_network_interface(self.interface);
                call.set_body(config.set_type(access_config::Type::OneToOneNat).set_or_clear_nat_ip(reserved.address)).submit(self.project).await
            }
            IpAddr::V6(_) => {
                let config = config.set_type(access_config::Type::DirectIpv6).set_name(EXTERNAL_IPV6).set_or_clear_external_ipv_6(reserved.address);
                let config = config.set_or_clear_external_ipv_6_prefix_length(reserved.prefix_length);
                self.update(&self.read().await?, NetworkInterface::new().set_stack_type(StackType::Ipv4Ipv6).set_ipv_6_access_configs([config])).await
            }
        }
        .map(Some)
    }

    async fn release(&self, current: &NetworkInterface, config: AccessConfig) -> Result<Operation, ProviderError> {
        let machine = &self.machine.identity.id;
        match self.ip {
            IpAddr::V4(_) => {
                let name = config.name.ok_or_else(|| ProviderError::incomplete(PROVIDER, machine))?;
                let call = instances::DeleteAccessConfigRequest::new().set_zone(self.zone).set_instance(machine).set_network_interface(self.interface);
                call.set_access_config(name).submit(self.project).await
            }
            IpAddr::V6(_) => {
                let is_dual = current.stack_type != Some(StackType::Ipv6Only);
                is_dual.ok_or_else(|| PROVIDER.refuse(machine, Refusal::Unsupported("a network interface with IPv6 alone keeps its address as long as the machine exists")))?;
                self.update(current, NetworkInterface::new().set_stack_type(StackType::Ipv4Only)).await
            }
        }
    }

    async fn vacate(&self, current: &NetworkInterface, config: AccessConfig) -> Result<Option<Operation>, ProviderError> {
        let sent = self.release(current, config).await?;
        self.project.finish(Some(&sent), "release the interface's ephemeral address", self.project.limits().step).await.map(|()| None)
    }

    async fn reserved(&self, address: &Observation<Address>, interface: &NetworkInterface, config: Option<&AccessConfig>) -> Result<model::Address, ProviderError> {
        let id = &address.identity.id;
        let is_near = address.location.region(PROVIDER).is_some_and(|region| self.machine.location.region(PROVIDER) == Some(region));
        is_near.ok_or_else(|| PROVIDER.refuse(id, "a machine takes a regional address of its own region"))?;
        let (reserved, rival) = join(current::<model::Address, _>(self.project, address), reservation(self.project, config)).await;
        let (_, reserved) = reserved?;
        let occupied = "its network interface holds another reserved address, which must be unassigned first";
        rival?.is_none().ok_or_else(|| PROVIDER.refuse(&self.machine.identity.id, Refusal::State(occupied)))?;
        let [range, joined] = [&reserved.subnetwork, &interface.subnetwork].map(|link| link.as_deref().map(resource_path));
        let is_fit = self.ip.is_ipv4() || range == joined && reserved.ipv_6_endpoint_type != Some(Ipv6EndpointType::Netlb);
        is_fit.ok_or_else(|| PROVIDER.refuse(id, "a machine takes an IPv6 range reserved for machines in the subnet of its network interface"))?;
        Ok(reserved)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Address {
    type Native = model::Address;

    const ENDPOINT: &'static str = NAME_PREFIX;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<model::Address, ProviderError>> {
        model::Address::list(project, Some("addressType = \"EXTERNAL\"".to_owned()))
    }

    async fn observe(project: &Project, native: model::Address) -> Result<Observation<Self>, ProviderError> {
        let instances = Instances::read(project, native.users.clone()).await?;
        observed(project, &native, &instances)
    }

    fn discover<'scope>(project: &'scope Project, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        observed_with(
            project.limits(),
            Self::rows(project, lookup),
            |addresses| Instances::read(project, addresses.iter().flatten().flat_map(|address| &address.users).cloned().collect()),
            |native, instances| ready(observed(project, &native, &instances.unwrap_or_default())),
        )
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let address = match (request.family, request.machine) {
            (AddressFamily::Ipv4, _) => model::Address::new().set_ip_version(IpVersion::Ipv4),
            (AddressFamily::Ipv6(Some(SubnetRange { subnet, endpoint })), _) => ranged(subnet, endpoint),
            (AddressFamily::Ipv6(None), Some(machine)) => {
                let (_, instance) = current::<model::Instance, _>(project, machine).await?;
                let subnet = instance.network_interfaces.first().and_then(|interface| interface.subnetwork.as_deref());
                ranged(subnet.ok_or_else(|| ProviderError::incomplete(PROVIDER, &machine.identity.id))?, Endpoint::Machine)
            }
            (AddressFamily::Ipv6(None), None) => return Err(PROVIDER.refuse("an external IPv6 range", Refusal::Invalid("it needs a subnet and an endpoint type, or the machine it is for"))),
        };
        project.insert::<Self, _>(&request, owner, address).await
    }

    async fn apply(project: &Project, address: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (place, ip) = (change.place(), address.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, &address.identity.id))?);
        let assignment = Assignment { project, zone: zone_of(project, &place.machine.location)?, machine: place.machine, interface: require_interface(place, PROVIDER)?, ip };
        let current = assignment.read().await?;
        let config = match ip {
            IpAddr::V4(_) => &current.access_configs,
            IpAddr::V6(_) => &current.ipv_6_access_configs,
        }
        .first()
        .cloned();
        let is_assigned = config.as_ref().is_some_and(|config| is_at(config, ip));
        match (change, config) {
            (Change::Unassign(_), Some(config)) if is_assigned => assignment.release(&current, config).await.map(Some),
            (Change::Assign(_) | Change::Move { .. }, config) if !is_assigned => {
                let reserved = assignment.reserved(address, &current, config.as_ref()).await?;
                let released = MutationBatch::default().then(config.map(|config| assignment.vacate(&current, config))).await?;
                released.then([assignment.assign(reserved)]).await.map(|sent| sent.operation)
            }
            (Change::Assign(_) | Change::Move { .. } | Change::Unassign(_), _) => Ok(None),
        }
    }
}

fn observed(project: &Project, native: &model::Address, instances: &Instances) -> Result<Observation<Address>, ProviderError> {
    let ip = native.address.as_deref().map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the reserved address"))?;
    let interface = |instance: &model::Instance| {
        let is_reached = |interface: &NetworkInterface| interface.access_configs.iter().chain(&interface.ipv_6_access_configs).any(|config| ip.is_some_and(|ip| is_at(config, ip)));
        instance.network_interfaces.iter().find(|interface| is_reached(interface))?.name.clone()
    };
    let attachment = |AttachedInstance { machine, location, instance }: AttachedInstance<'_>| Attachment { machine, location, interface: instance.and_then(interface), .. };
    let assigned = instances.attached(project, &native.users).map(attachment).collect();
    native.observation(matches!(native.status, Some(address::Status::Reserved | address::Status::InUse)), Address { ip, assigned, .. })
}

fn ranged(subnet: &str, endpoint: Endpoint) -> model::Address {
    let endpoint = match endpoint {
        Endpoint::Machine => Ipv6EndpointType::Vm,
        Endpoint::LoadBalancer => Ipv6EndpointType::Netlb,
    };
    model::Address::new().set_ip_version(IpVersion::Ipv6).set_subnetwork(subnet).set_ipv_6_endpoint_type(endpoint)
}

fn external(config: &AccessConfig) -> Option<&str> { [&config.nat_ip, &config.external_ipv_6].into_iter().flatten().map(String::as_str).find(|address| !address.is_empty()) }

fn is_at(config: &AccessConfig, ip: IpAddr) -> bool { external(config).is_some_and(|address| address.parse::<IpAddr>() == Ok(ip)) }

async fn reservation(project: &Project, config: Option<&AccessConfig>) -> Result<Option<model::Address>, ProviderError> {
    match config.and_then(external) {
        None => Ok(None),
        Some(ip) => model::Address::list(project, Some(format!("address = {ip:?}"))).try_filter(|native| ready(native.address.as_deref() == Some(ip))).try_next().await,
    }
}
