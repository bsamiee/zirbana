use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::{OptionFuture, join, join_all};
use futures::stream::BoxStream;
use google_cloud_compute_v1::model::instances::{SetTagsRequest, UpdateRequest};
use google_cloud_compute_v1::model::route::RouteStatus;
use google_cloud_compute_v1::model::{self, AttachedDiskInitializeParams, Instance};
use google_cloud_compute_v1::{model::instance::Status, model::instances::update_request::MostDisruptiveAllowedAction};
use ipnet::IpNet;
use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana_accounts::google::compute_engine::{Native, current, identified, last, resource_path};
use zirbana_accounts::google::{Mutation, Project};
use zirbana_accounts::{
    Discovery, Guarantees, Idempotency, Kind, Location, Lookup, MutationBatch, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Resource, Scope, Submission, Supplier, SyncStatus,
    uncontended,
};

use super::{PROVIDER, discover_by_network, insert, is_stale, linked, list_in_network, mark, remove};
use crate::networks::{NAME, named, part_name};
use crate::resources::{DesiredRoute, IpForwarding, IpForwardingRequest, Machine, NextHop, Route, RouteChange, RouteTable, RouteTableRequest};

// --- [VALUES] --------------------------------------------------------------------------

const PRIORITY: u32 = 0;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<RouteTable> for Project {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, RouteTable> {
        discover_by_network(
            self,
            |native: &model::Route| native.network.as_deref(),
            |network, natives| {
                let owners = natives.iter().map(|native| mark(native.description.as_deref())).unique();
                owners.map(|owner| table(network, natives, owner, Timestamp::now())).collect()
            },
        )
    }

    async fn find_order(&self, wanted: &RouteTableRequest<'_>, owner: Uuid) -> Result<Option<Observation<RouteTable>>, ProviderError> {
        let tag = named(owner);
        let members = join_all(wanted.members.iter().map(|machine| tagging(self, machine, wanted.subnet, &tag)));
        let (natives, members) = join(list_in_network::<model::Route>(self, wanted.network), members).await;
        let (natives, (taggings, faults)): (_, (Vec<_>, Vec<_>)) = (natives?, members.into_iter().partition_result());
        let refused = faults.into_iter().map(|error| error.refusal().map(|_| error.to_string()).ok_or(error)).collect::<Result<Vec<_>, _>>()?;
        let desired = |native: &model::Route| wanted.routes.get(&destination(native)?);
        let diverts = |native: &model::Route| matches!(desired(native), Some(DesiredRoute::Through(hop)) if next_hop(native).as_ref() != Some(hop));
        let rival = natives.iter().find(|native| native.tags.is_empty() && priority(native) == PRIORITY && diverts(native));
        let rival = rival.map(|native| format!("{} leads elsewhere with the highest priority", native.name.as_deref().unwrap_or_default()));
        let found = table(wanted.network, &natives, Some(owner), Timestamp::now());
        let is_served = taggings.iter().all(Option::is_none);
        let found = found.map(|table| RouteTable { subnets: is_served.then(|| wanted.subnet.to_owned()).into_iter().collect(), ..table });
        let found = Observation { failure: refused.into_iter().chain(rival).next(), ..found };
        Ok(Some(found).filter(|found| found.owner.is_some() || RouteTable::compare(found, wanted, PROVIDER, ()).status() == SyncStatus::Synced))
    }

    async fn create(&self, wanted: RouteTableRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let table = table(wanted.network, &[], None, Timestamp::now()).observed;
        Ok(Submission::new(named(owner), write(self, &wanted, owner, &table).await?))
    }

    async fn apply(&self, found: &Observation<RouteTable>, wanted: &RouteTableRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        write(self, wanted, PROVIDER.owner(found)?, &found.observed).await
    }

    async fn delete(&self, found: &Observation<RouteTable>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        MutationBatch::default().then(found.observed.routes.iter().filter(|route| route.owned).map(|route| remove::<model::Route>(self, &route.id))).await.map(|sent| sent.operation)
    }
}

async fn write(project: &Project, request: &RouteTableRequest<'_>, owner: Uuid, table: &RouteTable) -> Result<Option<Operation>, ProviderError> {
    let tag = named(owner);
    let (left, led): (Vec<_>, Vec<_>) = table.changes(request).partition_map(|change| match change {
        RouteChange::Delete(route) => Either::Left(route),
        RouteChange::Create { destination, next_hop } => Either::Right((destination, next_hop, None)),
        RouteChange::Replace { route, next_hop } => Either::Right((route.destination, next_hop, route.next_hop.as_ref())),
    });
    let led = led.into_iter().filter(|(_, next_hop, former)| *former != Some(*next_hop)).map(|(destination, next_hop, _)| {
        let address = next_hop.try_as_address_ref().ok_or_else(|| PROVIDER.refuse(destination, Refusal::Unsupported("a static route needs the address of its next hop")))?;
        let body = model::Route::new().set_description(owner).set_network(request.network).set_tags([&tag]).set_priority(PRIORITY);
        Ok((part_name(owner, format_args!("{destination} via {address}")), body.set_dest_range(destination.to_string()).set_next_hop_ip(address.to_string())))
    });
    let sent = match (led.collect::<Result<Vec<_>, ProviderError>>()?.as_slice(), left.as_slice()) {
        ([], []) => MutationBatch::default().then(request.members.iter().map(|machine| assign(project, machine, request.subnet, &tag))).await,
        ([], left) => MutationBatch::default().then(left.iter().map(|route| remove::<model::Route>(project, &route.id))).await,
        (led, _) => MutationBatch::default().then(led.iter().map(|(name, body)| insert(project, name, body.clone()))).await,
    };
    sent.map(|sent| sent.operation)
}

fn table(network: &str, natives: &[model::Route], owner: Option<Uuid>, now: Timestamp) -> Observation<RouteTable> {
    let is_own = |native: &model::Route| mark(native.description.as_deref()) == owner;
    let read = |native: &model::Route| {
        let at = destination(native)?;
        let is_beside = |other: &model::Route| other.name != native.name && other.dest_range == native.dest_range && (other.tags.is_empty() || other.tags == native.tags);
        let made = native.creation_timestamp.as_deref().and_then(|made| made.parse::<Timestamp>().ok());
        let is_spreading = made.is_some_and(|made| now.duration_since(made) < SignedDuration::from_mins(1));
        let gives_way = |other: &model::Route| priority(other) > priority(native) || is_own(other) && !is_spreading;
        let is_active = native.warnings.is_empty() && native.route_status.as_ref().is_none_or(|status| *status == RouteStatus::Active);
        let ready = is_active && natives.iter().filter(|other| is_beside(other)).all(gives_way);
        Some(Route { destination: at, id: native.name.clone()?, next_hop: next_hop(native), owned: owner.is_some() && is_own(native), ready })
    };
    let (own, others): (Vec<_>, Vec<_>) = natives.iter().partition(|native| is_own(native));
    let inherited = others.into_iter().filter(|native| native.tags.is_empty()).filter_map(read).collect();
    let table = RouteTable { network: network.to_owned(), subnets: BTreeSet::new(), routes: own.into_iter().filter_map(read).collect(), inherited };
    let id = owner.map_or_else(|| network.to_owned(), named);
    let owner = owner.filter(|_| !table.routes.is_empty()).map(Owner::Request);
    Observation::new(&id, &id, owner, true, table)
}

fn destination(native: &model::Route) -> Option<IpNet> { native.dest_range.as_deref()?.parse().ok() }

fn priority(native: &model::Route) -> u32 { native.priority.unwrap_or(1_000) }

fn next_hop(native: &model::Route) -> Option<NextHop> {
    let links: [(_, fn(String) -> NextHop); 3] = [(&native.next_hop_instance, NextHop::Machine), (&native.next_hop_gateway, NextHop::InternetGateway), (&native.next_hop_peering, NextHop::Peering)];
    let address = native.next_hop_ip.as_deref().and_then(|address| address.parse().ok()).map(NextHop::Address);
    address.or_else(|| links.into_iter().find_map(|(link, hop)| link.as_deref().map(|link| hop(resource_path(link).to_owned()))))
}

#[async_trait]
impl Kind<Project> for IpForwarding {
    type Native = Instance;

    const ENDPOINT: &'static str = NAME;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Instance, ProviderError>> { Instance::list(project, Some("canIpForward = true".to_owned())) }

    async fn observe(_: &Project, native: Instance) -> Result<Observation<Self>, ProviderError> {
        let interfaces = &native.network_interfaces;
        let addresses = interfaces.iter().flat_map(|held| held.network_ip.iter().chain(&held.ipv_6_address)).map(|address| address.parse().map(NextHop::Address));
        let machine = native.self_link.as_deref().map(|link| Ok(NextHop::Machine(resource_path(link).to_owned())));
        let next_hops = addresses.chain(machine).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode the machine's addresses"))?;
        let network = linked(interfaces.first().and_then(|held| held.network.as_deref()));
        native.observation(native.status == Some(Status::Running), Self { network, enabled: native.can_ip_forward == Some(true), marked: false, next_hops })
    }

    async fn find_order(project: &Project, wanted: &IpForwardingRequest<'_>, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        match member(project, wanted.machine, wanted.subnet).await {
            Err(error) if error.refusal() == Some(Refusal::Absent) => Ok(None),
            native => Self::observe(project, native?.observed).await.map(Some),
        }
    }

    async fn create(project: &Project, IpForwardingRequest { machine, subnet, .. }: IpForwardingRequest<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        member(project, machine, subnet).await.map(|_| Submission::new(&machine.identity.id, None))
    }

    async fn apply(project: &Project, found: &Observation<Self>, _: &IpForwardingRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { forward(project, found, true).await.map(Some) }

    async fn check_removal(project: &Project, found: &Observation<Self>) -> Result<(), ProviderError> {
        let routes = list_in_network::<model::Route>(project, &found.observed.network).await?;
        let is_used = routes.iter().filter_map(next_hop).any(|hop| found.observed.next_hops.contains(&hop));
        (!is_used).ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::State("a route still leads to the machine")))
    }

    async fn delete(project: &Project, found: &Observation<Self>, _: Uuid) -> Result<Option<Operation>, ProviderError> { forward(project, found, false).await.map(Some) }
}

async fn forward(project: &Project, found: &Observation<IpForwarding>, enabled: bool) -> Result<Operation, ProviderError> {
    let send = async || {
        let (path, native) = current::<Instance, _>(project, found).await?;
        let disks = native.disks.iter().cloned().map(|disk| disk.set_or_clear_initialize_params(None::<AttachedDiskInitializeParams>)).collect_vec();
        let call = UpdateRequest::new().set_zone(path.place.name()).set_instance(path.name).set_most_disruptive_allowed_action(MostDisruptiveAllowedAction::Refresh);
        call.set_body(native.set_disks(disks).set_can_ip_forward(enabled)).submit(project).await
    };
    uncontended(project.limits(), is_stale, send).await
}

async fn assign(project: &Project, machine: &Machine, subnet: &str, tag: &str) -> Result<Option<Operation>, ProviderError> {
    uncontended(project.limits(), is_stale, async || OptionFuture::from(tagging(project, machine, subnet, tag).await?.map(|call| call.submit(project))).await.transpose()).await
}

async fn tagging(project: &Project, machine: &Machine, subnet: &str, tag: &str) -> Result<Option<SetTagsRequest>, ProviderError> {
    let found = member(project, machine, subnet).await?;
    let Instance { name, zone, tags, .. } = found.observed;
    let mut tags = tags.unwrap_or_default();
    if tags.items.iter().any(|item| item == tag) {
        return Ok(None);
    }
    (found.owner == machine.owner.map(Owner::Request)).then_some(()).ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::Foreign))?;
    tags.items.push(tag.to_owned());
    let call = SetTagsRequest::new().set_zone(last(zone.as_deref()).unwrap_or_default()).set_instance(name.unwrap_or_default());
    Ok(Some(call.set_body(tags)))
}

async fn member(project: &Project, Machine { identity, zone, .. }: &Machine, subnet: &str) -> Result<Observation<Instance>, ProviderError> {
    let location = Location { region: None, zone: zone.clone() };
    let path = Instance::path(project, &location, &identity.id)?;
    let found = identity.confirm(PROVIDER, identified::<Instance>(project, path).await?)?;
    let inside = found.observed.network_interfaces.iter().filter(|held| held.subnetwork.as_deref().is_some_and(|link| resource_path(link) == subnet));
    let interface = inside.exactly_one().map_err(|_| PROVIDER.refuse(&identity.id, "it needs one network interface in the subnet"))?.clone();
    Ok(found.map(|native| native.set_network_interfaces([interface])))
}
