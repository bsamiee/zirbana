use core::future::ready;
use core::net::IpAddr;

use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::join;
use futures::stream::BoxStream;
use google_cloud_compute_v1::model::address::{IpVersion, Ipv6EndpointType};
use google_cloud_compute_v1::model::network_interface::StackType;
use google_cloud_compute_v1::model::{self, AccessConfig, NetworkInterface, access_config, address, instances};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Mutation, Native, current, resource_path, zone_of};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Identity, Kind, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Submission};

use super::{Address, AddressFamily, Change, Endpoint, Request, SubnetRange, finished, selected};
use crate::disks::google::{Attachable, placed_id};
use crate::machines::google::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Address {
    type Native = Attachable<model::Address>;

    const ENDPOINT: &'static str = "resource";

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Attachable<model::Address>, ProviderError>> {
        Attachable::listed(model::Address::list(project, Some("addressType = \"EXTERNAL\"".to_owned())))
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let address = match (request.family, request.machine) {
            (AddressFamily::Ipv4, _) => model::Address::new().set_ip_version(IpVersion::Ipv4),
            (AddressFamily::Ipv6(Some(SubnetRange { subnet, endpoint })), _) => ranged(subnet, endpoint),
            (AddressFamily::Ipv6(None), Some(machine)) => {
                let (_, instance) = current::<model::Instance, _>(project, machine).await?;
                let subnet = instance.network_interfaces.first().and_then(|held| held.subnetwork.as_deref());
                ranged(subnet.ok_or_else(|| ProviderError::incomplete(PROVIDER, &machine.identity.id))?, Endpoint::Machine)
            }
            (AddressFamily::Ipv6(None), None) => return Err(PROVIDER.refuse("an external IPv6 range", Refusal::Invalid("it needs a subnet and an endpoint type, or the machine it is for"))),
        };
        project.insert(Owner::name(<Self as Kind<Project>>::ENDPOINT, owner), address).await
    }

    async fn apply(project: &Project, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let ip = found.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, &found.identity.id))?;
        let (Change::Assign(place) | Change::Move { to: place, .. } | Change::Unassign(place)) = change;
        let (zone, machine, interface) = (zone_of(project, &place.machine.location)?, &place.machine.identity.id, selected(place, PROVIDER)?);
        let read = async || {
            let (_, instance) = current::<model::Instance, _>(project, place.machine).await?;
            instance.network_interfaces.into_iter().find(|held| held.name.as_deref() == Some(interface)).ok_or_else(|| ProviderError::incomplete(PROVIDER, machine))
        };
        let update = async |held: &NetworkInterface, body: NetworkInterface| {
            let call = instances::UpdateNetworkInterfaceRequest::new().set_zone(zone).set_instance(machine).set_network_interface(interface);
            call.set_body(body.set_or_clear_fingerprint(held.fingerprint.clone())).submit(project).await
        };
        let release = async |held: &NetworkInterface, config: AccessConfig| {
            if ip.is_ipv4() {
                let name = config.name.ok_or_else(|| ProviderError::incomplete(PROVIDER, machine))?;
                instances::DeleteAccessConfigRequest::new().set_zone(zone).set_instance(machine).set_network_interface(interface).set_access_config(name).submit(project).await
            } else {
                let is_dual = held.stack_type != Some(StackType::Ipv6Only);
                is_dual.ok_or_else(|| PROVIDER.refuse(machine, Refusal::Unsupported("a network interface with IPv6 alone keeps its address as long as the machine exists")))?;
                update(held, NetworkInterface::new().set_stack_type(StackType::Ipv4Only)).await
            }
        };
        let held = read().await?;
        let config = if ip.is_ipv4() { &held.access_configs } else { &held.ipv_6_access_configs }.first().cloned();
        let is_ours = config.as_ref().is_some_and(|config| is_at(config, ip));
        match (change, config) {
            (Change::Unassign(_), Some(config)) if is_ours => release(&held, config).await.map(Some),
            (Change::Assign(_) | Change::Move { .. }, config) if !is_ours => {
                let is_near = found.location.region(PROVIDER).is_some_and(|region| place.machine.location.region(PROVIDER) == Some(region));
                is_near.ok_or_else(|| PROVIDER.refuse(&found.identity.id, "a machine takes a regional address of its own region"))?;
                let (reserved, other) = join(current::<model::Address, _>(project, found), reservation(project, config.as_ref())).await;
                let (_, reserved) = reserved?;
                other?.is_none().ok_or_else(|| PROVIDER.refuse(machine, Refusal::State("its network interface holds another reserved address, which must be unassigned first")))?;
                let subnets = [&reserved.subnetwork, &held.subnetwork].map(|link| link.as_deref().map(resource_path));
                let is_fit = ip.is_ipv4() || subnets[0] == subnets[1] && reserved.ipv_6_endpoint_type != Some(Ipv6EndpointType::Netlb);
                is_fit.ok_or_else(|| PROVIDER.refuse(&found.identity.id, "a machine takes an IPv6 range reserved for machines in the subnet of its network interface"))?;
                let held = match config {
                    Some(config) => {
                        finished(project, &release(&held, config).await?, "release the interface's ephemeral address").await?;
                        read().await.map_err(ProviderError::unconfirmed)?
                    }
                    None => held,
                };
                let tier = reserved.network_tier.as_ref().and_then(address::NetworkTier::name).map(access_config::NetworkTier::from);
                let wanted = AccessConfig::new().set_or_clear_network_tier(tier);
                if ip.is_ipv4() {
                    let call = instances::AddAccessConfigRequest::new().set_zone(zone).set_instance(machine).set_network_interface(interface);
                    call.set_body(wanted.set_type(access_config::Type::OneToOneNat).set_or_clear_nat_ip(reserved.address)).submit(project).await.map(Some)
                } else {
                    let wanted = wanted.set_type(access_config::Type::DirectIpv6).set_name("External IPv6").set_or_clear_external_ipv_6(reserved.address);
                    let body = NetworkInterface::new().set_stack_type(StackType::Ipv4Ipv6);
                    update(&held, body.set_ipv_6_access_configs([wanted.set_or_clear_external_ipv_6_prefix_length(reserved.prefix_length)])).await.map(Some)
                }
            }
            _ => Ok(None),
        }
    }

    async fn observe(project: &Project, address: Attachable<model::Address>) -> Result<Observation<Self>, ProviderError> {
        let native = &address.native;
        let ip = native.address.as_deref().map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the reserved address"))?;
        let interface = |instance: &model::Instance| {
            let reaches = |interface: &&NetworkInterface| interface.access_configs.iter().chain(&interface.ipv_6_access_configs).any(|config| ip.is_some_and(|ip| is_at(config, ip)));
            instance.network_interfaces.iter().find(reaches)?.name.clone()
        };
        let assigned = address.attached(project, &native.users, interface).await?;
        let found = native.observation(matches!(native.status, Some(address::Status::Reserved | address::Status::InUse)), Self { ip, assigned })?;
        let requested = Owner::named(<Self as Kind<Project>>::ENDPOINT, &found.identity.id);
        let id = placed_id(native.self_link.as_deref(), "regions").unwrap_or(found.identity.id);
        Ok(Observation { identity: Identity { id, ..found.identity }, owner: found.owner.or(requested), ..found })
    }
}

fn ranged(subnet: &str, endpoint: Endpoint) -> model::Address {
    let endpoint = match endpoint {
        Endpoint::Machine => Ipv6EndpointType::Vm,
        Endpoint::LoadBalancer => Ipv6EndpointType::Netlb,
    };
    model::Address::new().set_ip_version(IpVersion::Ipv6).set_subnetwork(subnet).set_ipv_6_endpoint_type(endpoint)
}

fn external(config: &AccessConfig) -> Option<&str> { [&config.nat_ip, &config.external_ipv_6].into_iter().flatten().map(String::as_str).find(|held| !held.is_empty()) }

fn is_at(config: &AccessConfig, ip: IpAddr) -> bool { external(config).is_some_and(|held| held.parse::<IpAddr>() == Ok(ip)) }

async fn reservation(project: &Project, config: Option<&AccessConfig>) -> Result<Option<model::Address>, ProviderError> {
    match config.and_then(external) {
        None => Ok(None),
        Some(ip) => model::Address::list(project, Some(format!("address = {ip:?}"))).try_filter(|native| ready(native.address.as_deref() == Some(ip))).try_next().await,
    }
}
