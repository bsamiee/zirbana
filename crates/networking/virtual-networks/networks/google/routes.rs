use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::{join, join_all};
use futures::stream::BoxStream;
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::instances::update_request::MostDisruptiveAllowedAction;
use google_cloud_compute_v1::model::instances::{SetTagsRequest, UpdateRequest};
use google_cloud_compute_v1::model::route::RouteStatus;
use google_cloud_compute_v1::model::{self, AttachedDiskInitializeParams, Instance, NetworkInterface};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Mutation, Native, Path, current, resource_path};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Discovery, Kind, Location, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Submission, Supplier};

use super::{PROVIDER, by_network, linked, mark, uncontended, within};
use crate::networks::{NAME, held, named, part_name};
use crate::resources::{Forwarder, IpForwarding, Machine, NextHop, Route, RouteTable, Routing};

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_PRIORITY: u32 = 1_000;
const PROPAGATION: SignedDuration = SignedDuration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

enum Step<'native> {
    Insert { destination: IpNet, address: IpAddr, priority: u32 },
    Withdraw(&'native str),
    Wait,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<RouteTable> for Project {
    fn list(&self) -> Discovery<'_, RouteTable> {
        by_network(
            self,
            |native: &model::Route| native.network.as_deref(),
            |network, natives| {
                let owners = natives.iter().map(|native| mark(native.description.as_deref())).unique();
                owners.map(|owner| table(network, natives, owner)).collect()
            },
        )
    }

    async fn recover(&self, wanted: &Routing<'_>, owner: Uuid) -> Result<Option<Observation<RouteTable>>, ProviderError> {
        let (natives, untagged) = join(within::<model::Route>(self, wanted.network), untagged(self, wanted, owner)).await;
        let (natives, untagged) = (natives?, untagged?);
        let ready = !matches!(next(&natives, wanted, owner, Timestamp::now()), Ok(Some(Step::Wait)));
        let subnets = untagged.is_empty().then(|| wanted.subnet.to_owned()).into_iter().collect();
        let found = table(wanted.network, &natives, Some(owner)).map(|table| RouteTable { subnets, ..table });
        Ok(held(Observation { ready, ..found }, wanted, PROVIDER))
    }

    async fn create(&self, wanted: Routing<'_>, owner: Uuid) -> Result<Submission, ProviderError> { Ok(Submission::new(named(owner), write(self, &wanted, owner).await?)) }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<RouteTable>, wanted: &Routing<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        write(self, wanted, found.owning_request().ok_or_else(|| PROVIDER.refuse(&found.identity.id, "its routes need an owner"))?).await
    }

    async fn delete(&self, found: &Observation<RouteTable>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match found.observed.routes.iter().find(|route| route.owned) {
            Some(route) => withdraw(self, &route.id).await.map(Some),
            None => Ok(None),
        }
    }
}

async fn write(project: &Project, wanted: &Routing<'_>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
    let (tag, natives) = (named(owner), within::<model::Route>(project, wanted.network).await?);
    match next(&natives, wanted, owner, Timestamp::now())? {
        Some(Step::Insert { destination, address, priority }) => {
            let name = part_name(owner, format_args!("{destination} via {address} at {priority}"));
            let body = model::Route::new().set_description(owner).set_network(wanted.network).set_tags([tag]).set_priority(priority);
            let body = body.set_dest_range(destination.to_string()).set_next_hop_ip(address.to_string());
            uncontended(async || body.clone().insert(Path { place: "", name: &name }).submit(project).await).await.map(Some)
        }
        Some(Step::Withdraw(name)) => withdraw(project, name).await.map(Some),
        Some(Step::Wait) | None => {
            let untagged = untagged(project, wanted, owner).await?;
            let (mut sent, refused): (Vec<_>, Vec<_>) = join_all(untagged.into_iter().map(|machine| assign(project, machine, &tag))).await.into_iter().partition_result();
            let last = sent.pop();
            refused.into_iter().next().map_or(Ok(last.clone()), |error| Err(if last.is_some() { error.unconfirmed() } else { error }))
        }
    }
}

async fn withdraw(project: &Project, name: &str) -> Result<Operation, ProviderError> { uncontended(async || model::Route::delete(Path { place: "", name }).submit(project).await).await }

fn next<'native>(natives: &'native [model::Route], wanted: &Routing<'_>, owner: Uuid, now: Timestamp) -> Result<Option<Step<'native>>, ProviderError> {
    let own = natives.iter().filter(|native| mark(native.description.as_deref()) == Some(owner)).filter_map(destination);
    let stated = wanted.routes.iter().map(|(destination, hop)| (*destination, hop.as_ref()));
    let destinations = own.map(|destination| (destination, None)).chain(stated).collect::<BTreeMap<_, _>>();
    let steps = destinations.into_iter().filter_map(|(destination, hop)| step(natives, destination, hop, owner, now).transpose()).collect::<Result<Vec<_>, _>>()?;
    Ok(steps.into_iter().min_by_key(|step| matches!(step, Step::Wait)))
}

fn step<'native>(natives: &'native [model::Route], at: IpNet, hop: Option<&NextHop>, owner: Uuid, now: Timestamp) -> Result<Option<Step<'native>>, ProviderError> {
    let (own, others): (Vec<_>, Vec<_>) = natives.iter().filter(|native| destination(native) == Some(at)).partition(|native| mark(native.description.as_deref()) == Some(owner));
    let above = own.iter().map(|native| priority(native)).min().and_then(|held| held.checked_sub(1));
    let ceiling = others.iter().filter(|native| native.tags.is_empty()).map(|native| priority(native)).min().unwrap_or(DEFAULT_PRIORITY + 1);
    let (current, stale): (Vec<_>, Vec<_>) = own.into_iter().partition(|native| hop.is_some() && next_hop(native).as_ref() == hop && priority(native) < ceiling);
    match (hop, current.as_slice(), stale.as_slice()) {
        (Some(NextHop::Address(address)), [], _) => {
            let lowest = ceiling.checked_sub(1).ok_or_else(|| PROVIDER.refuse(at, Refusal::State("no route can take precedence over the one that leads to its destination")))?;
            Ok(Some(Step::Insert { destination: at, address: *address, priority: above.map_or(lowest, |above| above.min(lowest)) }))
        }
        (Some(_), [], _) => Err(PROVIDER.refuse(at, Refusal::Unsupported("a static route needs the address of its next hop"))),
        (Some(_), [current, ..], stale) if !is_active(current) || (!stale.is_empty() && is_spreading(current, now)) => Ok(Some(Step::Wait)),
        (_, _, [surplus, ..]) | (_, [_, surplus, ..], _) => Ok(surplus.name.as_deref().map(Step::Withdraw)),
        _ => Ok(None),
    }
}

fn table(network: &str, natives: &[model::Route], owner: Option<Uuid>) -> Observation<RouteTable> {
    let is_own = |native: &model::Route| mark(native.description.as_deref()) == owner;
    let applied = natives.iter().filter(|native| is_own(native) || native.tags.is_empty()).collect_vec();
    let leads = |native: &model::Route| {
        let mut others = applied.iter().filter(|other| owner.is_some() && other.name != native.name && destination(other) == destination(native));
        is_active(native) && others.all(|other| priority(other) > priority(native) && !(is_own(native) && is_own(other)))
    };
    let routes = |own: bool| {
        let read = |native: &model::Route| Some(Route { destination: destination(native)?, id: native.name.clone()?, next_hop: next_hop(native), owned: own && owner.is_some(), ready: leads(native) });
        applied.iter().filter(|native| is_own(native) == own).filter_map(|native| read(native)).collect::<BTreeSet<_>>()
    };
    let id = owner.map_or_else(|| network.to_owned(), named);
    let table = RouteTable { network: network.to_owned(), subnets: BTreeSet::new(), routes: routes(true), inherited: routes(false) };
    let owner = owner.filter(|_| !table.routes.is_empty()).map(Owner::Request);
    Observation::new(&id, &id, owner, true, table)
}

fn destination(native: &model::Route) -> Option<IpNet> { native.dest_range.as_deref()?.parse().ok() }

fn priority(native: &model::Route) -> u32 { native.priority.unwrap_or(DEFAULT_PRIORITY) }

fn next_hop(native: &model::Route) -> Option<NextHop> {
    let link = |link: Option<&str>| link.map(resource_path).map(str::to_owned);
    let address = native.next_hop_ip.as_deref().and_then(|address| address.parse().ok()).map(NextHop::Address);
    let machine = || link(native.next_hop_instance.as_deref()).map(NextHop::Machine);
    let gateway = || link(native.next_hop_gateway.as_deref()).map(NextHop::InternetGateway);
    address.or_else(machine).or_else(gateway).or_else(|| native.next_hop_peering.clone().map(NextHop::Peering))
}

fn is_active(native: &model::Route) -> bool { native.warnings.is_empty() && native.route_status.as_ref().is_none_or(|status| *status == RouteStatus::Active) }

fn is_spreading(native: &model::Route, now: Timestamp) -> bool {
    native.creation_timestamp.as_deref().and_then(|made| made.parse::<Timestamp>().ok()).is_some_and(|made| now.duration_since(made) < PROPAGATION)
}

// --- [MACHINES]

#[async_trait]
impl Kind<Project> for IpForwarding {
    type Native = Instance;

    const ENDPOINT: &'static str = NAME;
    const MARKS: bool = false;

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Instance, ProviderError>> { Instance::list(project, Some("canIpForward = true".to_owned())) }

    async fn observe(_: &Project, native: Instance) -> Result<Observation<Self>, ProviderError> { forwarding(&native, &native.network_interfaces.iter().collect_vec()) }

    async fn recover(project: &Project, wanted: &Forwarder<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let machine = located(wanted.machine);
        let (_, native) = current::<Instance, _>(project, &machine).await?;
        let found = forwarding(&native, &[interface(&native, wanted.subnet)?])?;
        Ok(Some(Observation { owner: Some(Owner::Request(owner)), ..found }))
    }

    async fn apply(project: &Project, found: &Observation<Self>, _: &Forwarder<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { forward(project, found, true).await.map(Some) }

    async fn check_removal(project: &Project, found: &Observation<Self>) -> Result<(), ProviderError> {
        let id = &found.identity.id;
        let link = format!("/zones/{}/instances/{id}", found.location.zone.as_deref().unwrap_or_default());
        let mut hops = within::<model::Route>(project, &found.observed.network).await?.into_iter().filter_map(|native| next_hop(&native));
        let is_used = hops.any(|hop| found.observed.next_hops.contains(&hop) || matches!(&hop, NextHop::Machine(machine) if machine.ends_with(&link)));
        (!is_used).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("a route still leads to the machine")))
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
    uncontended(send).await
}

async fn assign(project: &Project, machine: &Machine, tag: &str) -> Result<Operation, ProviderError> {
    let machine = located(machine);
    let send = async || {
        let (path, native) = current::<Instance, _>(project, &machine).await?;
        let tags = native.tags.unwrap_or_default();
        let items = tags.items.iter().map(String::as_str).chain([tag]).unique().map(str::to_owned).collect_vec();
        SetTagsRequest::new().set_zone(path.place).set_instance(path.name).set_body(tags.set_items(items)).submit(project).await
    };
    uncontended(send).await
}

async fn untagged<'machine>(project: &Project, wanted: &Routing<'machine>, owner: Uuid) -> Result<Vec<&'machine Machine>, ProviderError> {
    let tag = named(owner);
    let read = wanted.members.iter().map(async |machine| {
        let located = located(machine);
        let (_, native) = current::<Instance, _>(project, &located).await?;
        interface(&native, wanted.subnet)?;
        let is_tagged = native.tags.is_some_and(|tags| tags.items.contains(&tag));
        Ok((!is_tagged).then_some(*machine))
    });
    join_all(read).await.into_iter().filter_map(Result::transpose).collect()
}

fn located(machine: &Machine) -> Observation<()> {
    let Machine { identity, zone } = machine;
    Observation { location: Location { region: None, zone: zone.clone() }, ..Observation::new(&identity.id, &identity.immutable, None, true, ()) }
}

fn forwarding(native: &Instance, interfaces: &[&NetworkInterface]) -> Result<Observation<IpForwarding>, ProviderError> {
    let addresses = interfaces.iter().flat_map(|held| held.network_ip.iter().chain(&held.ipv_6_address)).map(|address| address.parse().map(NextHop::Address));
    let next_hops = addresses.collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode the machine's addresses"))?;
    let network = linked(interfaces.first().and_then(|held| held.network.as_deref()));
    native.observation(native.status == Some(Status::Running), IpForwarding { network, enabled: native.can_ip_forward == Some(true), next_hops })
}

fn interface<'instance>(native: &'instance Instance, subnet: &str) -> Result<&'instance NetworkInterface, ProviderError> {
    let inside = native.network_interfaces.iter().filter(|held| held.subnetwork.as_deref().is_some_and(|link| resource_path(link) == subnet));
    inside.exactly_one().map_err(|_| PROVIDER.refuse(native.name.as_deref().unwrap_or_default(), "it needs one network interface in the subnet"))
}
