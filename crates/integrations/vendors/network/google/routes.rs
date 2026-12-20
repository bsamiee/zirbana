use core::net::IpAddr;

use futures::TryStreamExt;
use google_cloud_compute_v1::client::{Instances, Routes};
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::route::{RouteStatus, RouteType};
use google_cloud_compute_v1::model::{Instance, NetworkInterface, Route, Tags};
use google_cloud_gax::paginator::ItemPaginator;
use google_cloud_lro::Poller;
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;

use super::{missing, read, refuse};
use crate::network::Error;
use crate::network::{CloudRoute, NextHop, RouteTable, VirtualMachine, route_name};
use crate::account::{Accounts, Provider};
use crate::error::sdk;

// --- [OBSERVATIONS] --------------------------------------------------------------------

pub(crate) async fn observe(accounts: &Accounts<'_>, project: &str, parent: &str, owner: &str) -> Result<RouteTable, Error> {
    let client = client(accounts, owner).await?;
    let filter = format!("network = {parent:?}");
    let routes = client.list().set_project(project).set_filter(filter).by_item().into_stream().try_collect::<Vec<_>>().await.map_err(sdk(Provider::Google, "list VPC routes"))?;
    let routes = routes
        .into_iter()
        .filter(|route| route.network.as_deref() == Some(parent))
        .filter(|route| route.tags.contains(&owner.to_owned()) || route.description.as_deref() == Some(owner))
        .map(|route| row(route, owner))
        .collect::<Result<_, _>>()?;
    Ok(RouteTable { routes, ..RouteTable::default() })
}

fn row(route: Route, owner: &str) -> Result<CloudRoute, Error> {
    let raw = route.dest_range.as_deref().ok_or_else(|| missing(owner))?;
    let destination = raw.parse::<IpNet>().map_err(sdk(Provider::Google, "decode a VPC route CIDR"))?;
    let id = route.name.ok_or_else(|| missing(owner))?;
    let identity = route.id.ok_or_else(|| missing(&id))?.to_string();
    let expected = route_name(owner, destination);
    let managed = id == expected && route.description.as_deref() == Some(owner) && route.tags == [owner];
    let ready = route.route_status.as_ref().is_none_or(|status| *status == RouteStatus::Active) && route.route_type.as_ref().is_none_or(|kind| *kind == RouteType::Static) && route.warnings.is_empty();
    let next_hop = route.next_hop_ip.map(|address| address.parse().map(NextHop::Address)).transpose().map_err(sdk(Provider::Google, "decode a VPC route next-hop address"))?;
    Ok(CloudRoute { destination, id, identity, version: route.creation_timestamp, next_hop, managed, ready })
}

// --- [VM SCOPE] ------------------------------------------------------------------------

pub(crate) async fn scope_instance(accounts: &Accounts<'_>, project: &str, parent: &str, subnet: &str, owner: &str, machine: VirtualMachine<'_>, desired: Option<bool>) -> Result<bool, Error> {
    let client = instances(accounts, machine.reference).await?;
    let (before, zone) = instance(&client, project, machine).await?;
    interface(&before, parent, subnet, machine.reference)?;
    let tags = before.tags.ok_or_else(|| missing(machine.reference))?;
    let attached = tags.items.iter().any(|tag| tag == owner);
    match desired {
        Some(wanted) if wanted != attached => {
            let fingerprint = tags.fingerprint.ok_or_else(|| missing(machine.reference))?;
            let retained = tags.items.into_iter().filter(|tag| tag != owner).chain(wanted.then(|| owner.to_owned()));
            let request = Tags::new().set_fingerprint(fingerprint).set_items(retained);
            client
                .set_tags()
                .set_project(project)
                .set_zone(zone)
                .set_instance(machine.reference)
                .set_request_id(Uuid::new_v4().to_string())
                .set_body(request)
                .poller()
                .until_done()
                .await
                .map_err(sdk(Provider::Google, "apply the subnet route selector"))?;
            let (after, _) = instance(&client, project, machine).await?;
            Ok(after.tags.is_some_and(|tags| tags.items.iter().any(|tag| tag == owner)))
        }
        _ => Ok(attached),
    }
}

pub(crate) async fn next_hop(accounts: &Accounts<'_>, project: &str, parent: &str, subnet: &str, prefix: IpNet, machine: VirtualMachine<'_>) -> Result<NextHop, Error> {
    let client = instances(accounts, machine.reference).await?;
    let (found, _) = instance(&client, project, machine).await?;
    (found.can_ip_forward == Some(true)).ok_or_else(|| refuse(machine.reference, "the VM was not configured with IP forwarding"))?;
    (found.status.as_ref() == Some(&Status::Running)).ok_or_else(|| refuse(machine.reference, "the gateway VM is not running"))?;
    let attached = interface(&found, parent, subnet, machine.reference)?;
    let candidate = match prefix {
        IpNet::V4(_) => attached.network_ip.as_deref(),
        IpNet::V6(_) => attached.ipv_6_address.as_deref(),
    };
    let address: IpAddr = candidate.ok_or_else(|| missing(machine.reference))?.parse().map_err(sdk(Provider::Google, "decode the gateway address"))?;
    prefix.contains(&address).ok_or_else(|| refuse(machine.reference, "the gateway IP does not belong to this subnet"))?;
    Ok(NextHop::Address(address))
}

async fn instance<'identity>(client: &Instances, project: &str, machine: VirtualMachine<'identity>) -> Result<(Instance, &'identity str), Error> {
    let zone = machine.zone.ok_or_else(|| refuse(machine.reference, "a gateway VM requires its native zone"))?;
    let found = client.get().set_project(project).set_zone(zone).set_instance(machine.reference).send().await.map_err(sdk(Provider::Google, "read the subnet member"))?;
    let same = found.id.is_some_and(|id| id.to_string() == machine.identity) && found.name.as_deref() == Some(machine.reference);
    same.ok_or_else(|| refuse(machine.reference, "the VM identity changed since its recorded allocation"))?;
    Ok((found, zone))
}

fn interface<'instance>(instance: &'instance Instance, parent: &str, subnet: &str, owner: &str) -> Result<&'instance NetworkInterface, Error> {
    instance
        .network_interfaces
        .iter()
        .filter(|nic| nic.network.as_deref() == Some(parent) && nic.subnetwork.as_deref() == Some(subnet))
        .exactly_one()
        .map_err(|_| refuse(owner, "one interface in this VPC and subnet is required"))
}

// --- [ROUTES] --------------------------------------------------------------------------

pub(crate) async fn reconcile(
    accounts: &Accounts<'_>,
    project: &str,
    parent: &str,
    owner: &str,
    destination: IpNet,
    hop: Option<&NextHop>,
    prior: Option<&CloudRoute>,
    attempt: Uuid,
) -> Result<Option<CloudRoute>, Error> {
    let name = route_name(owner, destination);
    let request = Route::new().set_name(&name).set_description(owner).set_network(parent).set_dest_range(destination.to_string()).set_tags([owner]);
    let request = match hop {
        Some(NextHop::Address(address)) => Some(request.set_next_hop_ip(address.to_string())),
        None => None,
        Some(NextHop::Interface(_)) => return Err(refuse(&name, "a static route needs a native instance or assigned IP address")),
    };
    let client = client(accounts, owner).await?;
    let current = lookup(&client, project, parent, owner, &name).await?;
    (current.as_ref() == prior).ok_or_else(|| refuse(&name, "the route changed before the request"))?;
    match prior {
        Some(previous) if previous.managed && hop.is_some() && previous.next_hop.as_ref() == hop => return Ok(Some(previous.clone())),
        Some(previous) if previous.managed => {
            client.delete().set_project(project).set_route(&name).poller().until_done().await.map_err(sdk(Provider::Google, "retire the prior static route"))?;
        }
        Some(_) => return Err(refuse(&name, "the route belongs to another owner")),
        None => {}
    }

    if let Some(request) = request {
        client.insert().set_project(project).set_body(request).set_request_id(attempt.to_string()).poller().until_done().await.map_err(sdk(Provider::Google, "create a scoped static route"))?;
    }
    lookup(&client, project, parent, owner, &name).await
}

async fn lookup(client: &Routes, project: &str, parent: &str, owner: &str, name: &str) -> Result<Option<CloudRoute>, Error> {
    let found = read(client.get().set_project(project).set_route(name).send().await, "read the static route")?;
    found
        .map(|observed| {
            (observed.network.as_deref() == Some(parent)).ok_or_else(|| refuse(name, "the route is outside the selected VPC"))?;
            row(observed, owner)
        })
        .transpose()
}

async fn client(accounts: &Accounts<'_>, owner: &str) -> Result<Routes, Error> {
    Routes::builder().with_credentials(accounts.google(owner).await?).build().await.map_err(|error| sdk(Provider::Google, "connect to Compute Routes")(error).into())
}

async fn instances(accounts: &Accounts<'_>, owner: &str) -> Result<Instances, Error> {
    Instances::builder().with_credentials(accounts.google(owner).await?).build().await.map_err(|error| sdk(Provider::Google, "connect to Compute Instances")(error).into())
}
