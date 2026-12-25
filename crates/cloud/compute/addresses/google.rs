use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::join;
use futures::stream::BoxStream;
use google_cloud_compute_v1::model::{self, AccessConfig, access_config, address, instances};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Mutation, Native, current, zone_of};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Identity, Kind, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Submission};

use super::{Address, AddressFamily, Change, Request, finished, selected};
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
        (request.family == AddressFamily::Ipv4).ok_or_else(|| PROVIDER.refuse("an external address", Refusal::Unsupported("an external IPv6 range needs a subnet and an endpoint type")))?;
        let address = model::Address::new().set_ip_version(address::IpVersion::Ipv4);
        project.insert(Owner::name(<Self as Kind<Project>>::ENDPOINT, owner), address).await
    }

    async fn apply(project: &Project, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let ip = found.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, &found.identity.id))?;
        ip.is_ipv4().ok_or_else(|| PROVIDER.refuse(ip, Refusal::Unsupported("an external IPv6 range follows the stack type of the network interface")))?;
        let (Change::Assign(place) | Change::Move { to: place, .. } | Change::Unassign(place)) = change;
        let (zone, machine, interface, ip) = (zone_of(project, &place.machine.location)?, &place.machine.identity.id, selected(place, PROVIDER)?, ip.to_string());
        let (_, instance) = current::<model::Instance, _>(project, place.machine).await?;
        let holder = instance.network_interfaces.into_iter().find(|held| held.name.as_deref() == Some(interface));
        let config = holder.and_then(|held| held.access_configs.into_iter().next());
        let is_ours = config.as_ref().is_some_and(|config| config.nat_ip.as_ref() == Some(&ip));
        let release = async |held: AccessConfig| {
            let name = held.name.ok_or_else(|| ProviderError::incomplete(PROVIDER, machine))?;
            instances::DeleteAccessConfigRequest::new().set_zone(zone).set_instance(machine).set_network_interface(interface).set_access_config(name).submit(project).await
        };
        match (change, config) {
            (Change::Unassign(_), Some(config)) if is_ours => release(config).await.map(Some),
            (Change::Assign(_) | Change::Move { .. }, config) if !is_ours => {
                let is_near = found.location.region(PROVIDER).is_some_and(|region| place.machine.location.region(PROVIDER) == Some(region));
                is_near.ok_or_else(|| PROVIDER.refuse(&found.identity.id, "a machine takes a regional address of its own region"))?;
                let (reserved, other) = join(current::<model::Address, _>(project, found), reservation(project, config.as_ref())).await;
                let (_, reserved) = reserved?;
                other?.is_none().ok_or_else(|| PROVIDER.refuse(machine, Refusal::State("its network interface holds another reserved address, which must be unassigned first")))?;
                if let Some(config) = config {
                    finished(project, &release(config).await?, "release the interface's ephemeral address").await?;
                }
                let tier = reserved.network_tier.as_ref().and_then(address::NetworkTier::name).map(access_config::NetworkTier::from);
                let wanted = AccessConfig::new().set_type(access_config::Type::OneToOneNat).set_nat_ip(ip).set_or_clear_network_tier(tier);
                let call = instances::AddAccessConfigRequest::new().set_zone(zone).set_instance(machine).set_network_interface(interface);
                call.set_body(wanted).submit(project).await.map(Some)
            }
            _ => Ok(None),
        }
    }

    async fn observe(project: &Project, address: Attachable<model::Address>) -> Result<Observation<Self>, ProviderError> {
        let native = &address.native;
        let ip = native.address.as_deref().map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the reserved address"))?;
        let interface = |instance: &model::Instance| {
            let reaches = |interface: &&model::NetworkInterface| {
                let (ipv4, ipv6) = (interface.access_configs.iter().map(|config| &config.nat_ip), interface.ipv_6_access_configs.iter().map(|config| &config.external_ipv_6));
                ipv4.chain(ipv6).any(|held| *held == native.address)
            };
            instance.network_interfaces.iter().find(reaches)?.name.clone()
        };
        let assigned = address.attached(project, &native.users, interface).await?;
        let found = native.observation(matches!(native.status, Some(address::Status::Reserved | address::Status::InUse)), Self { ip, assigned })?;
        let requested = Owner::named(<Self as Kind<Project>>::ENDPOINT, &found.identity.id);
        let id = placed_id(native.self_link.as_deref(), "regions").unwrap_or(found.identity.id);
        Ok(Observation { identity: Identity { id, ..found.identity }, owner: found.owner.or(requested), ..found })
    }
}

async fn reservation(project: &Project, config: Option<&AccessConfig>) -> Result<Option<model::Address>, ProviderError> {
    match config.and_then(|config| config.nat_ip.as_deref()) {
        None | Some("") => Ok(None),
        Some(ip) => model::Address::list(project, Some(format!("address = {ip:?}"))).try_next().await,
    }
}
