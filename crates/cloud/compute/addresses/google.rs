use async_trait::async_trait;
use google_cloud_compute_v1::model::{self, AccessConfig, access_config, address, instances};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Kind, Mutation, Native, Path, current, zone_of};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Observation, Operation, Owner, ProviderError, Refusal};

use super::{Address, AddressFamily, Change, Request, selected};
use crate::disks::google::attachments;
use crate::machines::google::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind for Address {
    type Native = model::Address;

    async fn body(_: &Project, _: &str, request: Request<'_>, _: Uuid) -> Result<model::Address, ProviderError> {
        (request.family == AddressFamily::Ipv4).ok_or_else(|| PROVIDER.refuse("an external address", Refusal::Unsupported("an external IPv6 range needs a subnet and an endpoint type")))?;
        Ok(model::Address::new().set_address_type(address::AddressType::External).set_ip_version(address::IpVersion::Ipv4))
    }

    async fn apply(project: &Project, path: Path<'_>, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Operation, ProviderError> {
        let ip = found.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, path.name))?.to_string();
        let (Change::Assign(place) | Change::Move { to: place, .. } | Change::Unassign(place)) = change;
        let (zone, machine, interface) = (zone_of(project, &place.machine.location)?, &place.machine.identity.id, selected(place, PROVIDER)?);
        if matches!(change, Change::Unassign(_)) {
            let (_, native) = current::<model::Instance, _>(project, place.machine).await?;
            let configs = native.network_interfaces.iter().filter(|held| held.name.as_deref() == Some(interface)).flat_map(|held| &held.access_configs);
            let config = configs.filter(|config| config.nat_ip.as_ref() == Some(&ip)).find_map(|config| config.name.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, machine))?;
            let call = instances::DeleteAccessConfigRequest::new().set_zone(zone).set_instance(machine).set_network_interface(interface);
            call.set_access_config(config).submit(project, request).await
        } else {
            let (_, held) = current::<model::Address, _>(project, found).await?;
            let tier = held.network_tier.as_ref().and_then(address::NetworkTier::name).map(access_config::NetworkTier::from);
            let config = AccessConfig::new().set_type(access_config::Type::OneToOneNat).set_nat_ip(ip).set_or_clear_network_tier(tier);
            let call = instances::AddAccessConfigRequest::new().set_zone(zone).set_instance(machine).set_network_interface(interface);
            call.set_body(config).submit(project, request).await
        }
    }

    async fn observe(project: &Project, native: model::Address) -> Result<Observation<Self>, ProviderError> {
        let ip = native.address.as_deref().map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the reserved address"))?;
        let holds = |instance: &model::Instance| {
            instance.network_interfaces.iter().find(|interface| interface.access_configs.iter().any(|config| config.nat_ip == native.address)).and_then(|interface| interface.name.clone())
        };
        let assigned = attachments(project, &native.users, holds).await?;
        let found = native.observation(matches!(native.status, Some(address::Status::Reserved | address::Status::InUse)), Self { ip, assigned })?;
        let requested = found.identity.id.strip_prefix("resource-").and_then(|id| id.parse().ok()).map(Owner::Request);
        Ok(Observation { owner: found.owner.or(requested), ..found })
    }
}
