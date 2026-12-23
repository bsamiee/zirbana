use core::net::IpAddr;
use std::collections::BTreeMap;

use futures::TryStreamExt;
use google_cloud_compute_v1::client::{Instances, Routes};
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::route::{RouteStatus, RouteType};
use google_cloud_compute_v1::model::{Instance, NetworkInterface, Operation, Route, Tags};
use google_cloud_gax::options::RequestOptionsBuilder;
use google_cloud_gax::paginator::ItemPaginator;
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;

use super::{missing, path, read, refuse, submitted};
use crate::account::{Accounts, Provider};
use crate::errors::{VendorsError, sdk};
use crate::network::{CloudRoute, NextHop, OperationScope, Outcome, RouteTable, VirtualMachine, route_name};

// --- [OBSERVATIONS] --------------------------------------------------------------------

pub(crate) async fn observe(accounts: &Accounts, project: &str, parent: &str, owner: &str) -> Result<RouteTable, VendorsError> {
    let client = client(accounts, owner).await?;
    let routes = routes(&client, project, parent, owner).await?;
    let routes = routes.values().flat_map(|group| visible(group)).collect();
    Ok(RouteTable { routes, ..RouteTable::default() })
}

async fn routes(client: &Routes, project: &str, parent: &str, owner: &str) -> Result<BTreeMap<IpNet, Vec<(CloudRoute, u32)>>, VendorsError> {
    let filter = format!("network = {parent:?}");
    let routes = client.list().set_project(project).set_filter(filter).by_item().into_stream().try_collect::<Vec<_>>().await.map_err(sdk(Provider::Google, "list VPC routes"))?;
    routes
        .into_iter()
        .filter(|route| route.network.as_deref().is_some_and(|link| path(link) == path(parent)))
        .filter(|route| route.tags.iter().any(|tag| tag == owner) || route.description.as_deref() == Some(owner))
        .map(|route| {
            let priority = route.priority.unwrap_or(1_000);
            row(route, owner).map(|row| (row.destination, (row, priority)))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|rows| {
            let mut grouped: BTreeMap<IpNet, Vec<(CloudRoute, u32)>> = rows.into_iter().into_group_map().into_iter().collect();
            grouped.values_mut().for_each(|group| group.sort_by(|left, right| route_order(left).cmp(&route_order(right))));
            grouped
        })
}

const fn route_order((route, priority): &(CloudRoute, u32)) -> (bool, u32, &str) { (!route.ready, *priority, route.id.as_str()) }

fn visible(group: &[(CloudRoute, u32)]) -> Vec<CloudRoute> {
    match group {
        [first, second] if first.0.managed && second.0.managed => {
            let mut selected = first.0.clone();
            selected.ready = false;
            vec![selected]
        }
        group => group.iter().map(|(route, _)| route.clone()).collect(),
    }
}

fn row(route: Route, owner: &str) -> Result<CloudRoute, VendorsError> {
    let raw = route.dest_range.as_deref().ok_or_else(|| missing(owner))?;
    let destination = raw.parse::<IpNet>().map_err(sdk(Provider::Google, "decode a VPC route CIDR"))?;
    let id = route.name.ok_or_else(|| missing(owner))?;
    let identity = route.id.ok_or_else(|| missing(&id))?.to_string();
    let expected = route_name(owner, destination);
    let generated = id.strip_prefix(&generation(owner, destination)).is_some_and(|id| id.len() == 20 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let managed = (id == expected || generated) && route.description.as_deref() == Some(owner) && route.tags == [owner];
    let ready = route.route_status.as_ref().is_none_or(|status| *status == RouteStatus::Active) && route.route_type.as_ref().is_none_or(|kind| *kind == RouteType::Static) && route.warnings.is_empty();
    let next_hop = route.next_hop_ip.map(|address| address.parse().map(NextHop::Address)).transpose().map_err(sdk(Provider::Google, "decode a VPC route next-hop address"))?;
    Ok(CloudRoute { destination, id, identity, version: route.creation_timestamp, next_hop, managed, ready })
}

fn generation(owner: &str, destination: IpNet) -> String {
    let key = Uuid::new_v5(&Uuid::NAMESPACE_URL, format!("{owner}/{destination}").as_bytes());
    format!("rt-{}-", key.simple())
}

// --- [VM SCOPE] ------------------------------------------------------------------------

pub(crate) async fn scope_instance(
    accounts: &Accounts,
    project: &str,
    parent: &str,
    subnet: &str,
    owner: &str,
    machine: VirtualMachine<'_>,
    desired: Option<(bool, Uuid)>,
) -> Result<Outcome<bool>, VendorsError> {
    let client = instances(accounts, machine.reference).await?;
    let (before, zone) = instance(&client, project, machine).await?;
    interface(&before, parent, subnet, machine.reference)?;
    let tags = before.tags.ok_or_else(|| missing(machine.reference))?;
    let attached = tags.items.iter().any(|tag| tag == owner);
    match desired {
        Some((wanted, attempt)) if wanted != attached => {
            let fingerprint = tags.fingerprint.ok_or_else(|| missing(machine.reference))?;
            let retained = tags.items.into_iter().filter(|tag| tag != owner).chain(wanted.then(|| owner.to_owned()));
            let request = Tags::new().set_fingerprint(fingerprint).set_items(retained);
            let attempt = Uuid::new_v5(&attempt, machine.identity.as_bytes());
            let operation = client
                .set_tags()
                .set_project(project)
                .set_zone(zone)
                .set_instance(machine.reference)
                .set_request_id(attempt.to_string())
                .with_idempotency(true)
                .set_body(request)
                .send()
                .await
                .map_err(sdk(Provider::Google, "apply the subnet route selector"))
                .map_err(VendorsError::mutation)?;
            let (done, receipt) = submitted(project, OperationScope::Zone(zone.to_owned()), machine.reference, attempt, operation)?;
            Ok(if done {
                match instance(&client, project, machine).await {
                    Ok((after, _)) if after.tags.as_ref().is_some_and(|observed_tags| observed_tags.items.iter().any(|tag| tag == owner) == wanted) => Outcome::Ready(wanted),
                    _ => receipt.pending(machine.reference),
                }
            } else {
                receipt.pending(machine.reference)
            })
        }
        _ => Ok(Outcome::Ready(attached)),
    }
}

pub(crate) async fn next_hop(accounts: &Accounts, project: &str, parent: &str, subnet: &str, prefix: IpNet, machine: VirtualMachine<'_>) -> Result<NextHop, VendorsError> {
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

async fn instance<'identity>(client: &Instances, project: &str, machine: VirtualMachine<'identity>) -> Result<(Instance, &'identity str), VendorsError> {
    let zone = machine.zone.ok_or_else(|| refuse(machine.reference, "a gateway VM requires its native zone"))?;
    let found = client.get().set_project(project).set_zone(zone).set_instance(machine.reference).send().await.map_err(sdk(Provider::Google, "read the subnet member"))?;
    let same = found.id.is_some_and(|id| id.to_string() == machine.identity) && found.name.as_deref() == Some(machine.reference);
    same.ok_or_else(|| refuse(machine.reference, "the VM identity changed since its recorded allocation"))?;
    Ok((found, zone))
}

fn interface<'instance>(instance: &'instance Instance, parent: &str, subnet: &str, owner: &str) -> Result<&'instance NetworkInterface, VendorsError> {
    instance
        .network_interfaces
        .iter()
        .filter(|nic| nic.network.as_deref().is_some_and(|link| path(link) == path(parent)) && nic.subnetwork.as_deref().is_some_and(|link| path(link) == path(subnet)))
        .exactly_one()
        .map_err(|_| refuse(owner, "one interface in this VPC and subnet is required"))
}

// --- [ROUTES] --------------------------------------------------------------------------

pub(crate) async fn reconcile(
    accounts: &Accounts,
    (project, parent): (&str, &str),
    owner: &str,
    destination: IpNet,
    hop: Option<&NextHop>,
    prior: Option<&CloudRoute>,
    attempt: Uuid,
) -> Result<Outcome<Option<CloudRoute>>, VendorsError> {
    let client = client(accounts, owner).await?;
    let mut routes = routes(&client, project, parent, owner).await?;
    let current = routes.remove(&destination).unwrap_or_default();
    let observed = visible(&current);
    let same = match observed.as_slice() {
        [] => prior.is_none(),
        [held] => prior == Some(held),
        _ => false,
    };
    (same && current.iter().all(|(route, _)| route.managed)).then_some(()).ok_or_else(|| refuse(owner, "the managed route changed before the request"))?;
    match (hop, current.as_slice()) {
        (None, []) => Ok(Outcome::Ready(None)),
        (None, [.., (held, _)]) => {
            let request = Uuid::new_v5(&attempt, held.identity.as_bytes());
            let (done, receipt) = remove(&client, project, held, request).await?;
            finished(&client, project, parent, owner, destination, None, (done, receipt)).await
        }
        (Some(NextHop::Interface(_) | NextHop::Peering(_)), _) => Err(refuse(owner, "a static route needs an assigned next-hop address")),
        (Some(hop @ NextHop::Address(_)), [(held, _)]) if held.next_hop.as_ref() == Some(hop) && held.ready => Ok(Outcome::Ready(Some(held.clone()))),
        (Some(hop @ NextHop::Address(address)), group) => {
            let suffix = attempt.simple().to_string();
            let name = format!("{}{suffix:.20}", generation(owner, destination));
            let by_name = group.iter().find(|(route, _)| route.id == name);
            let by_hop = group.iter().find(|(route, _)| route.next_hop.as_ref() == Some(hop));
            match (by_name, by_hop, group.len()) {
                (Some((existing, _)), _, _) if existing.next_hop.as_ref() != Some(hop) => Err(refuse(owner, "a replacement route already exists with another next hop or attempt")),
                (_, Some((candidate, _)), 2) if candidate.ready => {
                    let (old, _) = group.iter().find(|(route, _)| route.id != candidate.id).ok_or_else(|| missing(owner))?;
                    let request = Uuid::new_v5(&attempt, old.identity.as_bytes());
                    let (done, receipt) = remove(&client, project, old, request).await?;
                    finished(&client, project, parent, owner, destination, Some(hop), (done, receipt)).await
                }
                (Some((candidate, _)), _, _) => recover_pending(accounts, project, owner, &candidate.id, attempt).await,
                (None, Some((candidate, _)), _) => Err(refuse(&candidate.id, "the existing route with this next hop is not ready")),
                (None, None, 0 | 1) => {
                    let priority = group.first().map_or(1_000_u32, |(_, priority)| match priority {
                        1_000 => 999,
                        _ => 1_000,
                    });
                    let request = Route::new()
                        .set_name(&name)
                        .set_description(owner)
                        .set_network(parent)
                        .set_dest_range(destination.to_string())
                        .set_tags([owner])
                        .set_next_hop_ip(address.to_string())
                        .set_priority(priority);
                    let operation = client
                        .insert()
                        .set_project(project)
                        .set_request_id(attempt.to_string())
                        .with_idempotency(true)
                        .set_body(request)
                        .send()
                        .await
                        .map_err(sdk(Provider::Google, "create a scoped static route"))
                        .map_err(VendorsError::mutation)?;
                    let (done, receipt) = submitted(project, OperationScope::Global, &name, attempt, operation)?;
                    finished(&client, project, parent, owner, destination, Some(hop), (done, receipt)).await
                }
                _ => Err(refuse(owner, "a replacement route already exists with another next hop or attempt")),
            }
        }
    }
}

async fn remove(client: &Routes, project: &str, route: &CloudRoute, attempt: Uuid) -> Result<(bool, super::Receipt), VendorsError> {
    let found = read(client.get().set_project(project).set_route(&route.id).send().await, "compare the static route before deletion")?;
    let same = found.as_ref().and_then(|found| found.id).is_some_and(|id| id.to_string() == route.identity);
    same.then_some(()).ok_or_else(|| refuse(&route.id, "the static route changed before deletion"))?;
    let operation = client
        .delete()
        .set_project(project)
        .set_route(&route.id)
        .set_request_id(attempt.to_string())
        .with_idempotency(true)
        .send()
        .await
        .map_err(sdk(Provider::Google, "retire the prior static route"))
        .map_err(VendorsError::mutation)?;
    submitted(project, OperationScope::Global, &route.id, attempt, operation)
}

async fn finished(
    client: &Routes,
    project: &str,
    parent: &str,
    owner: &str,
    destination: IpNet,
    hop: Option<&NextHop>,
    (done, receipt): (bool, super::Receipt),
) -> Result<Outcome<Option<CloudRoute>>, VendorsError> {
    if done {
        let observed = routes(client, project, parent, owner).await;
        Ok(match (observed.as_ref().ok().and_then(|routes| routes.get(&destination)).map(Vec::as_slice), hop) {
            (None, None) if observed.is_ok() => Outcome::Ready(None),
            (Some([(held, _)]), Some(hop)) if held.ready && held.next_hop.as_ref() == Some(hop) => Outcome::Ready(Some(held.clone())),
            _ => receipt.pending(&destination.to_string()),
        })
    } else {
        Ok(receipt.pending(&destination.to_string()))
    }
}

async fn recover_pending(accounts: &Accounts, project: &str, owner: &str, route: &str, attempt: Uuid) -> Result<Outcome<Option<CloudRoute>>, VendorsError> {
    let operations = accounts.google(owner).await?.global_operations().await?;
    let request = attempt.to_string();
    let target = format!("projects/{project}/global/routes/{route}");
    let found = operations
        .list()
        .set_project(project)
        .set_filter(format!("clientOperationId = {request:?}"))
        .by_item()
        .into_stream()
        .try_filter(|operation| core::future::ready(operation.client_operation_id.as_deref() == Some(&request) && operation.target_link.as_deref().is_some_and(|link| path(link) == target)))
        .try_collect::<Vec<Operation>>()
        .await
        .map_err(sdk(Provider::Google, "recover a scoped static route operation"))?;
    match found.into_iter().at_most_one() {
        Ok(Some(operation)) => match submitted(project, OperationScope::Global, route, attempt, operation)? {
            (false, receipt) => Ok(receipt.pending(route)),
            (true, _) => Err(refuse(route, "the route operation finished before the route became ready")),
        },
        Ok(None) => Err(missing(route).unconfirmed()),
        Err(_) => Err(VendorsError::Ambiguous { provider: Provider::Google, resource: route.to_owned() }),
    }
}

async fn client(accounts: &Accounts, owner: &str) -> Result<Routes, VendorsError> { accounts.google(owner).await?.routes().await }

async fn instances(accounts: &Accounts, owner: &str) -> Result<Instances, VendorsError> { accounts.google(owner).await?.instances().await }
