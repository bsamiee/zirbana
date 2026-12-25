use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::{join, join_all};
use futures::stream::BoxStream;
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::instances::update_request::MostDisruptiveAllowedAction;
use google_cloud_compute_v1::model::instances::{SetTagsRequest, UpdateRequest};
use google_cloud_compute_v1::model::route::RouteStatus;
use google_cloud_compute_v1::model::{self, AttachedDiskInitializeParams, Instance};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Mutation, Native, Path, current, last, resource_path};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Discovery, Kind, Location, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Submission, Supplier, present};

use super::{PROVIDER, by_network, is_contended, linked, mark, within};
use crate::networks::{NAME, held, named, part_name, uncontended};
use crate::resources::{Forwarder, IpForwarding, Machine, NextHop, Route, RouteTable, Routing};

// --- [VALUES] --------------------------------------------------------------------------

const PRIORITY: u32 = 0;
const DEFAULT_PRIORITY: u32 = 1_000;
const PROPAGATION: SignedDuration = SignedDuration::from_mins(1);

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<RouteTable> for Project {
    fn list(&self) -> Discovery<'_, RouteTable> {
        by_network(
            self,
            |native: &model::Route| native.network.as_deref(),
            |network, natives| {
                let owners = natives.iter().map(|native| mark(native.description.as_deref())).unique();
                owners.map(|owner| table(network, natives, owner, Timestamp::now())).collect()
            },
        )
    }

    async fn recover(&self, wanted: &Routing<'_>, owner: Uuid) -> Result<Option<Observation<RouteTable>>, ProviderError> {
        let tag = named(owner);
        let members = join_all(wanted.members.iter().map(|machine| tagging(self, machine, wanted.subnet, &tag)));
        let (natives, members) = join(within::<model::Route>(self, wanted.network), members).await;
        let (natives, (taggings, faults)): (_, (Vec<_>, Vec<_>)) = (natives?, members.into_iter().partition_result());
        let refused = faults.into_iter().map(|error| error.refusal().map(|_| error.to_string()).ok_or(error)).collect::<Result<Vec<_>, _>>()?;
        let mut foremost = natives.iter().filter(|native| native.tags.is_empty() && priority(native) == PRIORITY);
        let rival = foremost.find(|native| destination(native).and_then(|at| wanted.routes.get(&at)?.as_ref()).is_some_and(|hop| next_hop(native).as_ref() != Some(hop)));
        let rival = rival.map(|native| format!("{} leads elsewhere with the highest priority", native.name.as_deref().unwrap_or_default()));
        let found = table(wanted.network, &natives, Some(owner), Timestamp::now());
        let is_served = taggings.iter().all(Option::is_none);
        let found = found.map(|table| RouteTable { subnets: is_served.then(|| wanted.subnet.to_owned()).into_iter().collect(), ..table });
        Ok(held(Observation { failure: refused.into_iter().chain(rival).next(), ..found }, wanted, PROVIDER))
    }

    async fn create(&self, wanted: Routing<'_>, owner: Uuid) -> Result<Submission, ProviderError> { Ok(Submission::new(named(owner), write(self, &wanted, owner, &BTreeSet::new()).await?)) }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<RouteTable>, wanted: &Routing<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(&found.identity.id, "its routes need an owner"))?;
        write(self, wanted, owner, &found.observed.routes).await
    }

    async fn delete(&self, found: &Observation<RouteTable>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match found.observed.routes.iter().find(|route| route.owned) {
            Some(route) => withdraw(self, &route.id).await,
            None => Ok(None),
        }
    }
}

async fn write(project: &Project, wanted: &Routing<'_>, owner: Uuid, held: &BTreeSet<Route>) -> Result<Option<Operation>, ProviderError> {
    let tag = named(owner);
    let (current, stale): (Vec<_>, Vec<_>) = held.iter().partition(|route| is_stated(wanted, route));
    let mut stated = wanted.routes.iter().filter_map(|(destination, hop)| Some((*destination, hop.as_ref()?)));
    let missing = stated.find(|(destination, _)| !current.iter().any(|route| route.destination == *destination));
    let replaced = stale.into_iter().find(|stale| current.iter().all(|route| route.ready || route.destination != stale.destination));
    match (missing, replaced) {
        (Some((destination, hop)), _) => {
            let address = hop.try_as_address_ref().ok_or_else(|| PROVIDER.refuse(destination, Refusal::Unsupported("a static route needs the address of its next hop")))?;
            let name = part_name(owner, format_args!("{destination} via {address}"));
            let body = model::Route::new().set_description(owner).set_network(wanted.network).set_tags([&tag]).set_priority(PRIORITY);
            let body = body.set_dest_range(destination.to_string()).set_next_hop_ip(address.to_string());
            uncontended(is_contended, async || body.clone().insert(Path { place: "", name: &name }).submit(project).await).await.map(Some)
        }
        (None, Some(route)) => withdraw(project, &route.id).await,
        (None, None) => {
            let sent = join_all(wanted.members.iter().map(|machine| assign(project, machine, wanted.subnet, &tag))).await;
            let (sent, refused): (Vec<_>, Vec<_>) = sent.into_iter().partition_result();
            match (refused.into_iter().next(), sent.into_iter().flatten().next_back()) {
                (None, operation) => Ok(operation),
                (Some(error), None) => Err(error),
                (Some(error), Some(_)) => Err(error.unconfirmed()),
            }
        }
    }
}

async fn withdraw(project: &Project, name: &str) -> Result<Option<Operation>, ProviderError> {
    present(uncontended(is_contended, async || model::Route::delete(Path { place: "", name }).submit(project).await).await)
}

fn is_stated(wanted: &Routing<'_>, route: &Route) -> bool { wanted.routes.get(&route.destination) == Some(&route.next_hop) }

fn table(network: &str, natives: &[model::Route], owner: Option<Uuid>, now: Timestamp) -> Observation<RouteTable> {
    let is_own = |native: &model::Route| mark(native.description.as_deref()) == owner;
    let read = |native: &model::Route| {
        let at = destination(native)?;
        let is_beside = |other: &model::Route| other.name != native.name && other.dest_range == native.dest_range && (other.tags.is_empty() || other.tags == native.tags);
        let gives_way = |other: &model::Route| priority(other) > priority(native) || is_own(other) && !is_spreading(native, now);
        let ready = is_active(native) && natives.iter().filter(|other| is_beside(other)).all(gives_way);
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

fn priority(native: &model::Route) -> u32 { native.priority.unwrap_or(DEFAULT_PRIORITY) }

fn next_hop(native: &model::Route) -> Option<NextHop> {
    let links: [(_, fn(String) -> NextHop); 3] = [(&native.next_hop_instance, NextHop::Machine), (&native.next_hop_gateway, NextHop::InternetGateway), (&native.next_hop_peering, NextHop::Peering)];
    let address = native.next_hop_ip.as_deref().and_then(|address| address.parse().ok()).map(NextHop::Address);
    address.or_else(|| links.into_iter().find_map(|(link, hop)| link.as_deref().map(|link| hop(resource_path(link).to_owned()))))
}

fn is_active(native: &model::Route) -> bool { native.warnings.is_empty() && native.route_status.as_ref().is_none_or(|status| *status == RouteStatus::Active) }

fn is_spreading(native: &model::Route, now: Timestamp) -> bool {
    native.creation_timestamp.as_deref().and_then(|made| made.parse::<Timestamp>().ok()).is_some_and(|made| now.duration_since(made) < PROPAGATION)
}

#[async_trait]
impl Kind<Project> for IpForwarding {
    type Native = Instance;

    const ENDPOINT: &'static str = NAME;
    const MARKS: bool = false;

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Instance, ProviderError>> { Instance::list(project, Some("canIpForward = true".to_owned())) }

    async fn observe(_: &Project, native: Instance) -> Result<Observation<Self>, ProviderError> {
        let interfaces = &native.network_interfaces;
        let addresses = interfaces.iter().flat_map(|held| held.network_ip.iter().chain(&held.ipv_6_address)).map(|address| address.parse().map(NextHop::Address));
        let machine = native.self_link.as_deref().map(|link| Ok(NextHop::Machine(resource_path(link).to_owned())));
        let next_hops = addresses.chain(machine).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode the machine's addresses"))?;
        let network = linked(interfaces.first().and_then(|held| held.network.as_deref()));
        native.observation(native.status == Some(Status::Running), Self { network, enabled: native.can_ip_forward == Some(true), next_hops })
    }

    async fn recover(project: &Project, wanted: &Forwarder<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        match member(project, wanted.machine, wanted.subnet).await {
            Err(error) if error.refusal().is_some() => Ok(None),
            native => Ok(Some(Observation { owner: Some(Owner::Request(owner)), ..Self::observe(project, native?).await? })),
        }
    }

    async fn create(project: &Project, Forwarder { machine, subnet, .. }: Forwarder<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        member(project, machine, subnet).await.map(|_| Submission::new(&machine.identity.id, None))
    }

    async fn apply(project: &Project, found: &Observation<Self>, _: &Forwarder<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { forward(project, found, true).await.map(Some) }

    async fn check_removal(project: &Project, found: &Observation<Self>) -> Result<(), ProviderError> {
        let routes = within::<model::Route>(project, &found.observed.network).await?;
        let is_used = routes.iter().filter_map(next_hop).any(|hop| found.observed.next_hops.contains(&hop));
        (!is_used).ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::State("a route still leads to the machine")))
    }

    async fn delete(project: &Project, found: &Observation<Self>, _: Uuid) -> Result<Option<Operation>, ProviderError> { forward(project, found, false).await.map(Some) }
}

async fn forward(project: &Project, found: &Observation<IpForwarding>, enabled: bool) -> Result<Operation, ProviderError> {
    let send = async || {
        let (path, native) = current::<Instance, _>(project, found).await?;
        let disks = native.disks.iter().cloned().map(|disk| disk.set_or_clear_initialize_params(None::<AttachedDiskInitializeParams>)).collect_vec();
        let call = UpdateRequest::new().set_zone(path.place).set_instance(path.name).set_most_disruptive_allowed_action(MostDisruptiveAllowedAction::Refresh);
        call.set_body(native.set_disks(disks).set_can_ip_forward(enabled)).submit(project).await
    };
    uncontended(is_contended, send).await
}

async fn assign(project: &Project, machine: &Machine, subnet: &str, tag: &str) -> Result<Option<Operation>, ProviderError> {
    let send = async || match tagging(project, machine, subnet, tag).await? {
        Some(call) => call.submit(project).await.map(Some),
        None => Ok(None),
    };
    uncontended(is_contended, send).await
}

async fn tagging(project: &Project, machine: &Machine, subnet: &str, tag: &str) -> Result<Option<SetTagsRequest>, ProviderError> {
    let Instance { name, zone, tags, .. } = member(project, machine, subnet).await?;
    let tags = tags.unwrap_or_default();
    let items = tags.items.iter().map(String::as_str).chain([tag]).unique().map(str::to_owned).collect_vec();
    let call = SetTagsRequest::new().set_zone(last(zone.as_deref()).unwrap_or_default()).set_instance(name.unwrap_or_default());
    Ok((items.len() > tags.items.len()).then(|| call.set_body(tags.set_items(items))))
}

async fn member(project: &Project, Machine { identity, zone }: &Machine, subnet: &str) -> Result<Instance, ProviderError> {
    let located = Observation { location: Location { region: None, zone: zone.clone() }, ..Observation::new(&identity.id, &identity.immutable, None, true, ()) };
    let (_, native) = current::<Instance, _>(project, &located).await?;
    let inside = native.network_interfaces.iter().filter(|held| held.subnetwork.as_deref().is_some_and(|link| resource_path(link) == subnet));
    let interface = inside.exactly_one().map_err(|_| PROVIDER.refuse(&identity.id, "it needs one network interface in the subnet"))?.clone();
    Ok(native.set_network_interfaces([interface]))
}
