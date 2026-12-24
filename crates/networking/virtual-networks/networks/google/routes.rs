use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::instances::SetTagsRequest;
use google_cloud_compute_v1::model::route::{RouteStatus, RouteType};
use google_cloud_compute_v1::model::{self, Instance, NetworkInterface, Tags};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Mutation, Native, Path, resource_path};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Discovery, Observation, Operation, Owner, Progress, ProviderError, Refusal, Resource, Standing, Submission, Supplier};

use super::PROVIDER;
use crate::networks::{named, part_name};
use crate::resources::{Forwarder, IpForwarding, Machine, NextHop, Route, RouteTable, Routing};

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_PRIORITY: u32 = 1_000;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<RouteTable> for Project {
    fn list(&self) -> Discovery<'_, RouteTable> {
        let grouped = stream::once(model::Route::list(self, None).try_collect::<Vec<_>>()).map_ok(|natives| {
            let tables = natives.into_iter().into_group_map_by(|native| (network_of(native).to_owned(), mark(native)));
            let described = tables.into_iter().map(|((network, owner), held)| {
                let id = owner.map_or_else(|| network.clone(), named);
                let routes = held.iter().filter_map(|native| route(native, owner)).collect();
                Ok(Observation::new(&id, &id, owner.map(Owner::Request), true, RouteTable { network, subnets: BTreeSet::new(), routes, inherited: BTreeSet::new() }))
            });
            stream::iter(described.collect_vec())
        });
        grouped.try_flatten().boxed()
    }

    async fn recover(&self, wanted: &Routing<'_>, owner: Uuid) -> Result<Option<Observation<RouteTable>>, ProviderError> {
        let tag = named(owner);
        let held = candidates(self, wanted.network, &tag, owner).await?.into_iter().map(|(route, _)| (route.destination, route)).into_group_map();
        let routes = held.into_values().flat_map(|held| match held.as_slice() {
            [first, second, ..] if first.owned && second.owned => vec![Route { ready: false, ..first.clone() }],
            _ => held,
        });
        let is_tagged = untagged(self, &tag, wanted).await?.is_empty();
        let table = RouteTable { network: wanted.network.to_owned(), subnets: is_tagged.then(|| wanted.subnet.to_owned()).into_iter().collect(), routes: routes.collect(), inherited: BTreeSet::new() };
        let mark = table.routes.iter().any(|route| route.owned).then_some(Owner::Request(owner));
        let found = Observation::new(&tag, &tag, mark, true, table);
        Ok(Some(found).filter(|found| found.owner.is_some() || RouteTable::compare(found, wanted, PROVIDER) == Standing::Settled))
    }

    async fn create(&self, wanted: Routing<'_>, owner: Uuid) -> Result<Submission, ProviderError> { Ok(Submission::new(named(owner), write(self, &wanted, owner, Uuid::new_v4()).await?)) }

    async fn apply(&self, found: &Observation<RouteTable>, wanted: &Routing<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        write(self, wanted, found.owning_request().ok_or_else(|| PROVIDER.refuse(&found.identity.id, "its routes need an owner"))?, attempt).await
    }

    async fn delete(&self, found: &Observation<RouteTable>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        match found.observed.routes.iter().find(|route| route.owned) {
            Some(route) => withdraw(self, &route.id, attempt).await.map(Some),
            None => Ok(None),
        }
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
}

async fn candidates(account: &Project, network: &str, tag: &str, owner: Uuid) -> Result<Vec<(Route, u32)>, ProviderError> {
    let listed = model::Route::list(account, None).try_collect::<Vec<_>>().await?.into_iter().filter(|native| network_of(native) == network && native.tags.iter().any(|held| held == tag));
    let candidates = listed.filter_map(|native| Some((route(&native, Some(owner))?, native.priority.unwrap_or(DEFAULT_PRIORITY))));
    Ok(candidates.sorted_by(|(left, first), (right, second)| (!left.ready, first, &left.id).cmp(&(!right.ready, second, &right.id))).collect())
}

async fn write(account: &Project, wanted: &Routing<'_>, owner: Uuid, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let tag = named(owner);
    let refused = |reason| Err(PROVIDER.refuse(&tag, Refusal::State(reason)));
    let held = candidates(account, wanted.network, &tag, owner).await?;
    let stale = held.iter().filter(|(route, _)| route.owned).map(|(route, _)| (route.destination, None));
    let stated = BTreeMap::from_iter(stale.chain(wanted.routes.iter().map(|(destination, hop)| (*destination, hop.as_ref()))));
    for (destination, hop) in stated {
        let (current, other): (Vec<_>, Vec<_>) = held.iter().filter(|(route, _)| route.destination == destination).partition(|(route, _)| hop.is_some() && route.next_hop.as_ref() == hop);
        match (hop, current.as_slice(), other.as_slice()) {
            (_, _, others) if others.iter().any(|(route, _)| !route.owned) => return refused("a route to the destination has another owner"),
            (None, _, []) => {}
            (Some(_), [(route, _)], []) if route.ready => {}
            (None, _, [(previous, _), ..]) => return withdraw(account, &previous.id, attempt).await.map(Some),
            (Some(_), [(route, _)], [(previous, _), ..]) if route.ready => return withdraw(account, &previous.id, attempt).await.map(Some),
            (Some(NextHop::Address(address)), [], [] | [_]) => {
                let priority = if other.first().is_some_and(|(_, priority)| *priority == DEFAULT_PRIORITY) { DEFAULT_PRIORITY - 1 } else { DEFAULT_PRIORITY };
                let body = model::Route::new().set_description(owner).set_network(wanted.network).set_dest_range(destination.to_string()).set_tags([&tag]);
                let name = part_name(owner, format_args!("{destination} via {address} at {priority}"));
                let call = body.set_next_hop_ip(address.to_string()).set_priority(priority).insert(Path { place: "", name: &name });
                return call.submit(account, Uuid::new_v5(&attempt, name.as_bytes())).await.map(Some);
            }
            (Some(NextHop::Address(_)), ..) => return refused("the static routes of one destination are not ready"),
            (Some(_), ..) => return Err(PROVIDER.refuse(&tag, Refusal::Unsupported("a static route needs the address of its next hop"))),
        }
    }
    let Some(machine) = untagged(account, &tag, wanted).await?.into_iter().next() else { return Ok(None) };
    let tags = instance(account, machine).await?.tags.unwrap_or_default();
    let body = Tags::new().set_or_clear_fingerprint(tags.fingerprint).set_items(tags.items.into_iter().chain([tag]));
    let call = SetTagsRequest::new().set_zone(machine.zone.as_deref().unwrap_or_default()).set_instance(&machine.identity.id).set_body(body);
    call.submit(account, Uuid::new_v5(&attempt, machine.identity.immutable.as_bytes())).await.map(Some)
}

async fn withdraw(account: &Project, name: &str, attempt: Uuid) -> Result<Operation, ProviderError> {
    model::Route::delete(Path { place: "", name }).submit(account, Uuid::new_v5(&attempt, name.as_bytes())).await
}

async fn untagged<'machine>(account: &Project, tag: &str, wanted: &Routing<'machine>) -> Result<Vec<&'machine Machine>, ProviderError> {
    let read = wanted.members.iter().map(async |machine| {
        let instance = instance(account, machine).await?;
        interface(&instance, wanted.subnet).ok_or_else(|| PROVIDER.refuse(&machine.identity.id, "it needs one network interface in the subnet"))?;
        let is_tagged = instance.tags.is_some_and(|tags| tags.items.iter().any(|held| held == tag));
        Ok((!is_tagged).then_some(*machine))
    });
    join_all(read).await.into_iter().filter_map(Result::transpose).collect()
}

fn route(native: &model::Route, owner: Option<Uuid>) -> Option<Route> {
    let is_active = native.route_status.as_ref().is_none_or(|status| *status == RouteStatus::Active) && native.route_type.as_ref().is_none_or(|kind| *kind == RouteType::Static);
    Some(Route {
        destination: native.dest_range.as_deref()?.parse().ok()?,
        id: native.name.clone()?,
        next_hop: native.next_hop_ip.as_deref().and_then(|address| address.parse().ok()).map(NextHop::Address),
        owned: owner.is_some() && mark(native) == owner,
        ready: is_active && native.warnings.is_empty(),
    })
}

fn mark(native: &model::Route) -> Option<Uuid> { native.description.as_deref()?.parse().ok() }

fn network_of(native: &model::Route) -> &str { native.network.as_deref().map_or_default(resource_path) }

#[async_trait]
impl Supplier<IpForwarding> for Project {
    fn list(&self) -> Discovery<'_, IpForwarding> {
        let gateways = Instance::list(self, None).try_filter(|native| ready(native.can_ip_forward == Some(true)));
        gateways.map(|native| native.and_then(|native| forwarding(&native, &native.network_interfaces.iter().collect::<Vec<_>>()))).boxed()
    }

    async fn recover(&self, wanted: &Forwarder<'_>, _: Uuid) -> Result<Option<Observation<IpForwarding>>, ProviderError> {
        let native = instance(self, wanted.machine).await?;
        let held = interface(&native, wanted.subnet).ok_or_else(|| PROVIDER.refuse(&wanted.machine.identity.id, "it needs one network interface in the subnet"))?;
        forwarding(&native, &[held]).map(Some)
    }
}

fn forwarding(native: &Instance, interfaces: &[&NetworkInterface]) -> Result<Observation<IpForwarding>, ProviderError> {
    let addresses = interfaces.iter().flat_map(|held| held.network_ip.iter().chain(&held.ipv_6_address)).map(|address| address.parse().map(NextHop::Address));
    let next_hops = addresses.collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode the machine's addresses"))?;
    let network = interfaces.first().and_then(|held| held.network.as_deref()).map_or_default(resource_path).to_owned();
    native.observation(native.status == Some(Status::Running), IpForwarding { network, enabled: native.can_ip_forward == Some(true), next_hops })
}

async fn instance(account: &Project, machine: &Machine) -> Result<Instance, ProviderError> {
    let id = &machine.identity.id;
    let zone = machine.zone.as_deref().ok_or_else(|| PROVIDER.refuse(id, "a machine is identified within its zone"))?;
    let found = Instance::read(account, Path { place: zone, name: id }).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    found.id.is_some_and(|held| held.to_string() == machine.identity.immutable).then_some(found).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))
}

fn interface<'instance>(instance: &'instance Instance, subnet: &str) -> Option<&'instance NetworkInterface> {
    instance.network_interfaces.iter().filter(|interface| interface.subnetwork.as_deref().is_some_and(|link| resource_path(link) == subnet)).exactly_one().ok()
}
