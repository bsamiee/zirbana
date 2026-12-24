use std::collections::{BTreeMap, BTreeSet};

use futures::TryStreamExt;
use futures::future::join_all;
use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::route::{RouteStatus, RouteType};
use google_cloud_compute_v1::model::{self, Instance, NetworkInterface, Tags};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Location, resource_path};
use zirbana_accounts::google::items;
use zirbana_accounts::{Observation, Operation, Owner, ProviderError, Refusal};

use super::{NAME, Networks, PROVIDER, Request, missing, rule_name, submit};
use crate::networks::Machine;
use crate::resources::{IpForwarding, NextHop, Resource, Route, RouteTable};

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_PRIORITY: u32 = 1_000;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    async fn routes(&self) -> Result<client::Routes, ProviderError> { self.0.client.open(client::Routes::builder()).await }

    async fn instances(&self) -> Result<client::Instances, ProviderError> { self.0.client.open(client::Instances::builder()).await }

    pub(super) async fn native_routes(&self) -> Result<Vec<model::Route>, ProviderError> {
        let listed = items(self.routes().await?.list().set_project(&self.0.id).by_item()).try_collect().await;
        listed.map_err(ProviderError::sdk(PROVIDER, "list VPC routes"))
    }

    // --- [TABLES]

    async fn candidates(&self, request: &Request<'_>, tag: &str) -> Result<Vec<(Route, u32)>, ProviderError> {
        let listed = self.native_routes().await?.into_iter().filter(|native| network_of(native) == request.network_id() && native.tags.iter().any(|held| held == tag));
        let candidates = listed.filter_map(|native| Some((route(&native, Some(request.owner))?, native.priority.unwrap_or(DEFAULT_PRIORITY))));
        Ok(candidates.sorted_by(|(left, first), (right, second)| (!left.ready, first, &left.id).cmp(&(!right.ready, second, &right.id))).collect())
    }

    pub(super) async fn route_table(&self, request: &Request<'_>, subnet: &str, members: &[&Machine]) -> Result<Observation<Resource>, ProviderError> {
        let tag = request.lookup().name(NAME).into_owned();
        let held = self.candidates(request, &tag).await?.into_iter().map(|(route, _)| (route.destination, route)).into_group_map();
        let routes = held.into_values().flat_map(|held| match held.as_slice() {
            [first, second, ..] if first.owned && second.owned => vec![Route { ready: false, ..first.clone() }],
            _ => held,
        });
        let untagged = self.untagged(&tag, subnet, members).await?;
        let table = RouteTable {
            network: request.network_id().to_owned(),
            subnets: untagged.is_empty().then(|| subnet.to_owned()).into_iter().collect(),
            routes: routes.collect(),
            inherited: BTreeSet::new(),
        };
        Ok(Observation::new(&tag, &tag, Some(Owner::Request(request.owner)), true, table.into()))
    }

    pub(super) async fn put_routes(&self, request: &Request<'_>, routes: &BTreeMap<IpNet, Option<NextHop>>, members: &[&Machine], attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let tag = request.lookup().name(NAME).into_owned();
        let refused = |reason| Err(PROVIDER.refuse(&*tag, Refusal::State(reason)));
        let held = self.candidates(request, &tag).await?;
        let stale = held.iter().filter(|(route, _)| route.owned).map(|(route, _)| (route.destination, None));
        let wanted = BTreeMap::from_iter(stale.chain(routes.iter().map(|(destination, hop)| (*destination, hop.as_ref()))));
        for (destination, hop) in wanted {
            let (current, other): (Vec<_>, Vec<_>) = held.iter().filter(|(route, _)| route.destination == destination).partition(|(route, _)| hop.is_some() && route.next_hop.as_ref() == hop);
            match (hop, current.as_slice(), other.as_slice()) {
                (_, _, others) if others.iter().any(|(route, _)| !route.owned) => return refused("a route to the destination has another owner"),
                (None, _, []) => {}
                (Some(_), [(route, _)], []) if route.ready => {}
                (None, _, [(previous, _), ..]) => return self.delete_route(&previous.id, attempt).await.map(Some),
                (Some(_), [(route, _)], [(previous, _), ..]) if route.ready => return self.delete_route(&previous.id, attempt).await.map(Some),
                (Some(NextHop::Address(address)), [], [] | [_]) => {
                    let priority = if other.first().is_some_and(|(_, priority)| *priority == DEFAULT_PRIORITY) { DEFAULT_PRIORITY - 1 } else { DEFAULT_PRIORITY };
                    let body = model::Route::new()
                        .set_name(rule_name(request.owner, format_args!("{destination} via {address} at {priority}")))
                        .set_description(request.owner.to_string())
                        .set_network(request.network_id())
                        .set_dest_range(destination.to_string())
                        .set_tags([&tag])
                        .set_next_hop_ip(address.to_string())
                        .set_priority(priority);
                    let attempt = Uuid::new_v5(&attempt, destination.to_string().as_bytes());
                    return submit!(self, Location::Global, self.routes().await?.insert().set_body(body), attempt, "create the static route").map(Some);
                }
                (Some(NextHop::Address(_)), ..) => return refused("the static routes of one destination are not ready"),
                (Some(_), ..) => return Err(PROVIDER.refuse(&*tag, Refusal::Unsupported("a static route needs the address of its next hop"))),
            }
        }
        self.tag(&tag, members, attempt).await
    }

    pub(super) async fn delete_route(&self, name: &str, attempt: Uuid) -> Result<Operation, ProviderError> {
        let attempt = Uuid::new_v5(&attempt, name.as_bytes());
        submit!(self, Location::Global, self.routes().await?.delete().set_route(name), attempt, "delete the static route")
    }

    // --- [MEMBERS]

    async fn untagged(&self, tag: &str, subnet: &str, members: &[&Machine]) -> Result<Vec<String>, ProviderError> {
        let read = members.iter().map(async |machine| {
            let instance = self.instance(machine).await?;
            interface(&instance, subnet).ok_or_else(|| PROVIDER.refuse(&machine.identity.id, "it needs one network interface in the subnet"))?;
            let is_tagged = instance.tags.is_some_and(|tags| tags.items.iter().any(|held| held == tag));
            Ok((!is_tagged).then(|| machine.identity.id.clone()))
        });
        join_all(read).await.into_iter().filter_map(Result::transpose).collect()
    }

    async fn tag(&self, tag: &str, members: &[&Machine], attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        for machine in members {
            let instance = self.instance(machine).await?;
            let tags = instance.tags.ok_or_else(|| missing(&machine.identity.id))?;
            if tags.items.iter().any(|held| held == tag) {
                continue;
            }
            let zone = machine.zone.as_deref().unwrap_or_default();
            let body = Tags::new().set_or_clear_fingerprint(tags.fingerprint).set_items(tags.items.into_iter().chain([tag.to_owned()]));
            let call = self.instances().await?.set_tags().set_zone(zone).set_instance(&machine.identity.id).set_body(body);
            let attempt = Uuid::new_v5(&attempt, machine.identity.immutable.as_bytes());
            return submit!(self, Location::Zone(zone.to_owned()), call, attempt, "tag the machine for its subnet's routes").map(Some);
        }
        Ok(None)
    }

    pub(super) async fn ip_forwarding(&self, network: &str, subnet: &str, machine: &Machine) -> Result<Observation<Resource>, ProviderError> {
        let id = &machine.identity.id;
        let instance = self.instance(machine).await?;
        let held = interface(&instance, subnet).ok_or_else(|| PROVIDER.refuse(id, "it needs one network interface in the subnet"))?;
        let addresses = held.network_ip.iter().chain(&held.ipv_6_address).map(|address| address.parse().map(NextHop::Address));
        let next_hops = addresses.collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode the machine's addresses"))?;
        let forwarding = IpForwarding { network: network.to_owned(), enabled: instance.can_ip_forward == Some(true), next_hops };
        Ok(Observation::new(id, &machine.identity.immutable, None, instance.status == Some(Status::Running), forwarding.into()))
    }

    async fn instance(&self, machine: &Machine) -> Result<Instance, ProviderError> {
        let id = &machine.identity.id;
        let zone = machine.zone.as_deref().ok_or_else(|| PROVIDER.refuse(id, "a machine is identified within its zone"))?;
        let answer = self.instances().await?.get().set_project(&self.0.id).set_zone(zone).set_instance(id).send().await;
        let found = answer.map_err(ProviderError::sdk(PROVIDER, "read the subnet's machine"))?;
        found.id.is_some_and(|held| held.to_string() == machine.identity.immutable).then_some(found).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))
    }
}

pub(super) fn tables(routes: Vec<model::Route>) -> Vec<Result<Observation<Resource>, ProviderError>> {
    let networks = routes.into_iter().into_group_map_by(|native| network_of(native).to_owned());
    let described = networks.into_iter().map(|(network, held)| {
        let table = RouteTable { network: network.clone(), subnets: BTreeSet::new(), routes: held.iter().filter_map(|native| route(native, None)).collect(), inherited: BTreeSet::new() };
        Ok(Observation::new(&network, &network, None, true, table.into()))
    });
    described.collect()
}

fn route(native: &model::Route, owner: Option<Uuid>) -> Option<Route> {
    let marked = native.description.as_deref().and_then(|text| text.parse().ok());
    let is_active = native.route_status.as_ref().is_none_or(|status| *status == RouteStatus::Active) && native.route_type.as_ref().is_none_or(|kind| *kind == RouteType::Static);
    Some(Route {
        destination: native.dest_range.as_deref()?.parse().ok()?,
        id: native.name.clone()?,
        next_hop: native.next_hop_ip.as_deref().and_then(|address| address.parse().ok()).map(NextHop::Address),
        owned: owner.is_some() && marked == owner,
        ready: is_active && native.warnings.is_empty(),
    })
}

fn network_of(native: &model::Route) -> &str { native.network.as_deref().map_or_default(resource_path) }

fn interface<'instance>(instance: &'instance Instance, subnet: &str) -> Option<&'instance NetworkInterface> {
    instance.network_interfaces.iter().filter(|interface| interface.subnetwork.as_deref().is_some_and(|link| resource_path(link) == subnet)).exactly_one().ok()
}
