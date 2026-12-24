use async_trait::async_trait;
use futures::{FutureExt, StreamExt, TryStreamExt};
use google_cloud_compute_v1::client::{Addresses, Instances};
use google_cloud_compute_v1::model::{self, AccessConfig, RegionSetLabelsRequest, access_config, address, addresses_scoped_list};
use uuid::Uuid;
use zirbana_accounts::compute_engine::Location as Place;
use zirbana_accounts::google::{Project, items, optional};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Replay, Scope, Submission, Supplier};

use super::{Address, AddressFamily, Change, Request, selected};
use crate::disks::google::attachments;
use crate::machines::google::{PROVIDER, last, listed, marked, marks, named, submit, unchanged, zone_of};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Address> for Project {
    fn list(&self) -> Discovery<'_, Address> { addresses(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> {
        match region(self, self.location()) {
            Ok(region) => match native(self, region, &lookup.name("resource")).await? {
                Some(found) => observe(self, found).await.map(Some),
                None => Ok(None),
            },
            Err(_) => lookup.select(PROVIDER, addresses(self, Some(&lookup.name("resource")))).await,
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (request.family == AddressFamily::Ipv4).ok_or_else(|| PROVIDER.refuse("an external address", Refusal::Unsupported("an external IPv6 range needs a subnet and an endpoint type")))?;
        let region = region(self, self.location())?;
        let name = Lookup::Owner(owner).name("resource").into_owned();
        let body = model::Address::new().set_name(&name).set_address_type(address::AddressType::External).set_ip_version(address::IpVersion::Ipv4);
        let call = self.client.open(Addresses::builder()).await?.insert().set_region(region).set_body(body);
        let operation = submit!(self, Place::Region(region.to_owned()), call, owner, "reserve the Compute Engine address")?;
        Ok(Submission::new(name, operation))
    }

    async fn mark(&self, found: &Observation<Address>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (region, held) = current(self, found).await?;
        let body = RegionSetLabelsRequest::new().set_or_clear_label_fingerprint(held.label_fingerprint).set_labels(held.labels.into_iter().chain(marks(owner)));
        let call = self.client.open(Addresses::builder()).await?.set_labels().set_region(region).set_resource(&found.identity.id).set_body(body);
        submit!(self, Place::Region(region.to_owned()), call, owner, "label the Compute Engine address with its owner").map(Some)
    }

    async fn apply(&self, found: &Observation<Address>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let ip = found.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, &found.identity.id))?.to_string();
        let (Change::Assign(place) | Change::Move { to: place, .. } | Change::Unassign(place)) = change;
        let (zone, machine, interface) = (zone_of(self, &place.machine.location)?, &place.machine.identity.id, selected(place, PROVIDER)?);
        let client = self.client.open(Instances::builder()).await?;
        if matches!(change, Change::Unassign(_)) {
            let native = unchanged(self, zone, place.machine).await?;
            let configs = native.network_interfaces.iter().filter(|held| held.name.as_deref() == Some(interface)).flat_map(|held| &held.access_configs);
            let config = configs.filter(|config| config.nat_ip.as_ref() == Some(&ip)).find_map(|config| config.name.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, machine))?;
            let call = client.delete_access_config().set_zone(zone).set_instance(machine).set_access_config(config).set_network_interface(interface);
            submit!(self, Place::Zone(zone.to_owned()), call, request, "unassign the Compute Engine address")
        } else {
            let (_, held) = current(self, found).await?;
            let tier = held.network_tier.as_ref().and_then(address::NetworkTier::name).map(access_config::NetworkTier::from);
            let config = AccessConfig::new().set_type(access_config::Type::OneToOneNat).set_nat_ip(ip).set_or_clear_network_tier(tier);
            let call = client.add_access_config().set_zone(zone).set_instance(machine).set_network_interface(interface).set_body(config);
            submit!(self, Place::Zone(zone.to_owned()), call, request, "assign the Compute Engine address")
        }
        .map(Some)
    }

    async fn delete(&self, found: &Observation<Address>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let region = region(self, &found.location)?;
        let call = self.client.open(Addresses::builder()).await?.delete().set_region(region).set_address(&found.identity.id);
        submit!(self, Place::Region(region.to_owned()), call, request, "release the Compute Engine address").map(Some)
    }
}

fn region<'place>(project: &'place Project, location: &'place Location) -> Result<&'place str, ProviderError> {
    let of = |place: &'place Location| place.region.as_deref().or_else(|| place.zone.as_deref()?.rsplit_once('-').map(|(region, _)| region));
    of(location).or_else(|| of(project.location())).ok_or_else(|| PROVIDER.refuse(&project.id, "a reserved address needs a region"))
}

async fn native(project: &Project, region: &str, name: &str) -> Result<Option<model::Address>, ProviderError> {
    let answer = project.client.open(Addresses::builder()).await?.get().set_project(&project.id).set_region(region).set_address(name).send().await;
    optional(answer, "read the Compute Engine address")
}

async fn current<'found>(project: &'found Project, found: &'found Observation<Address>) -> Result<(&'found str, model::Address), ProviderError> {
    let (region, id) = (region(project, &found.location)?, &found.identity.id);
    let held = native(project, region, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    (held.id.map(|number| number.to_string()).as_ref() == Some(&found.identity.immutable)).then_some((region, held)).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))
}

fn addresses<'scope>(project: &'scope Project, name: Option<&str>) -> Discovery<'scope, Address> {
    let filter = name.map(|name| format!("name = {name:?}"));
    let pages = async move {
        let client = project.client.open(Addresses::builder()).await?;
        let request = client.aggregated_list().set_project(&project.id).set_or_clear_filter(filter);
        Ok::<_, ProviderError>(listed(
            items(request.by_item()),
            |held| {
                let warning = held.warning.filter(|warning| warning.code != Some(addresses_scoped_list::warning::Code::NoResultsOnPage));
                (held.addresses, warning.and_then(|warning| warning.message))
            },
            move |native| observe(project, native),
        ))
    };
    pages.into_stream().try_flatten().boxed()
}

async fn observe(project: &Project, native: model::Address) -> Result<Observation<Address>, ProviderError> {
    let (name, immutable) = named(native.name.as_ref(), native.id)?;
    let ip = native.address.as_deref().map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the reserved address"))?;
    let holds = |instance: &model::Instance| {
        instance.network_interfaces.iter().find(|interface| interface.access_configs.iter().any(|config| config.nat_ip == native.address)).and_then(|interface| interface.name.clone())
    };
    let assigned = attachments(project, &native.users, holds).await?;
    let owner = marked(&native.labels).or_else(|| name.strip_prefix("resource-")?.parse().ok().map(Owner::Request));
    let ready = matches!(native.status, Some(address::Status::Reserved | address::Status::InUse));
    Ok(Observation { name: Some(name.clone()), location: Location { region: last(native.region.as_deref()), zone: None }, ..Observation::new(name, immutable, owner, ready, Address { ip, assigned }) })
}
