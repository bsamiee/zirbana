use core::future::ready;
use core::net::IpAddr;
use std::collections::BTreeMap;

use futures::TryStreamExt;
use futures::future::join_all;
use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::route::{RouteStatus, RouteType};
use google_cloud_compute_v1::model::{self, Instance, NetworkInterface, Tags};
use google_cloud_gax::options::RequestOptionsBuilder;
use google_cloud_gax::paginator::ItemPaginator;
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::google::{Location, optional, resource_path};
use zirbana_accounts::{Provider, ProviderError};

use super::{Machine, NextHop, Route, RouteChange, RouteTable, TableAttachment, TableIdentity, gateway_prefix};
use crate::networks::google::{Networks, missing, refused};
use crate::networks::{Network, is_same};
use crate::operations::{Operation, Outcome};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

const DEFAULT_PRIORITY: u32 = 1_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Routes {
    pub networks: Networks,
    pub network: String,
    pub subnet: String,
    pub owner: String,
    pub tag: String,
}

struct Candidate {
    route: Route,
    priority: u32,
}

impl Routes {
    pub async fn read(&self) -> Result<RouteTable, ProviderError> {
        let candidates = self.candidates(&self.client().await?).await?;
        Ok(RouteTable { routes: candidates.values().flat_map(|group| selected(group)).collect(), ..RouteTable::default() })
    }

    async fn candidates(&self, client: &client::Routes) -> Result<BTreeMap<IpNet, Vec<Candidate>>, ProviderError> {
        let listed = client
            .list()
            .set_project(&self.networks.project)
            .set_filter(format!("network = {:?}", self.network))
            .by_item()
            .into_stream()
            .try_collect::<Vec<_>>()
            .await
            .map_err(ProviderError::sdk(PROVIDER, "list VPC routes"))?;
        let candidates = listed
            .into_iter()
            .filter(|native| native.network.as_deref().is_some_and(|link| is_same(PROVIDER, link, &self.network)))
            .filter(|native| native.tags.contains(&self.tag) || native.description.as_ref() == Some(&self.owner))
            .map(|native| self.candidate(native))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(candidates
            .into_iter()
            .sorted_by(|left, right| (!left.route.ready, left.priority, &left.route.id).cmp(&(!right.route.ready, right.priority, &right.route.id)))
            .map(|candidate| (candidate.route.destination, candidate))
            .into_group_map()
            .into_iter()
            .collect())
    }

    fn candidate(&self, native: model::Route) -> Result<Candidate, ProviderError> {
        let priority = native.priority.unwrap_or(DEFAULT_PRIORITY);
        let destination = native.dest_range.as_deref().ok_or_else(|| missing(&self.owner))?.parse().map_err(ProviderError::sdk(PROVIDER, "decode a route's range"))?;
        let id = native.name.ok_or_else(|| missing(&self.owner))?;
        let identity = native.id.ok_or_else(|| missing(&id))?.to_string();
        let is_generated = id.strip_prefix(&self.name_prefix(destination)).is_some_and(|suffix| suffix.len() == 20 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let managed = is_generated && native.description.as_ref() == Some(&self.owner) && native.tags == [self.tag.as_str()];
        let ready = native.route_status.is_none_or(|status| status == RouteStatus::Active) && native.route_type.is_none_or(|kind| kind == RouteType::Static) && native.warnings.is_empty();
        let next_hop = native.next_hop_ip.map(|address| address.parse().map(NextHop::Address)).transpose().map_err(ProviderError::sdk(PROVIDER, "decode a route's next hop address"))?;
        Ok(Candidate { route: Route { destination, id, identity, revision: native.creation_timestamp, next_hop, managed, ready }, priority })
    }

    fn name_prefix(&self, destination: IpNet) -> String { format!("rt-{}-", Uuid::new_v5(&Uuid::NAMESPACE_URL, format!("{}/{destination}", self.owner).as_bytes()).simple()) }

    // --- [ROUTES]

    pub(super) async fn update(&self, _: Option<&TableIdentity>, change: RouteChange<'_>, request: Uuid) -> Result<Outcome<Option<Route>>, ProviderError> {
        let RouteChange { destination, next_hop, previous } = change;
        let client = self.client().await?;
        let current = self.candidates(&client).await?.remove(&destination).unwrap_or_default();
        let is_unchanged = match selected(&current).as_slice() {
            [] => previous.is_none(),
            [held] => previous == Some(held),
            _ => false,
        };
        (is_unchanged && current.iter().all(|candidate| candidate.route.managed)).ok_or_else(|| refused(&self.owner, "the managed route changed before the request"))?;
        let address = match (next_hop, current.as_slice()) {
            (None, []) => return Ok(Outcome::Ready(None)),
            (None, [.., last]) => return self.remove(&client, &last.route, change, request).await,
            (Some(NextHop::Interface(_) | NextHop::Machine(_) | NextHop::NatGateway(_) | NextHop::Peering(_)), _) =>
                return Err(refused(&self.owner, "a static route needs an assigned next hop address")),
            (Some(NextHop::Address(_)), [only]) if only.route.ready && only.route.next_hop.as_ref() == next_hop => return Ok(Outcome::Ready(Some(only.route.clone()))),
            (Some(NextHop::Address(address)), _) => address,
        };
        let name = format!("{}{:.20}", self.name_prefix(destination), request.simple().to_string());
        let named = current.iter().find(|candidate| candidate.route.id == name);
        let matching = current.iter().find(|candidate| candidate.route.next_hop.as_ref() == next_hop);
        let conflict = || refused(&self.owner, "a replacement route already exists with another next hop or request");
        match (named, matching, current.as_slice()) {
            (Some(existing), _, _) if existing.route.next_hop.as_ref() != next_hop => Err(conflict()),
            (_, Some(replacement), [first, second]) if replacement.route.ready => {
                let replaced = if first.route.id == replacement.route.id { second } else { first };
                self.remove(&client, &replaced.route, change, request).await
            }
            (Some(existing), _, _) => self.resume(&existing.route.id, request).await,
            (None, Some(existing), _) => Err(refused(&existing.route.id, "the existing route with this next hop is not ready")),
            (None, None, [] | [_]) => {
                let priority = if current.first().is_some_and(|candidate| candidate.priority == DEFAULT_PRIORITY) { DEFAULT_PRIORITY - 1 } else { DEFAULT_PRIORITY };
                let body = model::Route::new()
                    .set_name(&name)
                    .set_description(&self.owner)
                    .set_network(&self.network)
                    .set_dest_range(destination.to_string())
                    .set_tags([&self.tag])
                    .set_next_hop_ip(address.to_string())
                    .set_priority(priority);
                let answer = client.insert().set_project(&self.networks.project).set_request_id(request.to_string()).with_idempotency(true).set_body(body).send().await;
                let submitted = self.networks.submitted(Location::Global, &name, request, answer, "create a static route")?;
                self.settled(&client, change, submitted).await
            }
            (None, None, _) => Err(conflict()),
        }
    }

    async fn remove(&self, client: &client::Routes, route: &Route, change: RouteChange<'_>, request: Uuid) -> Result<Outcome<Option<Route>>, ProviderError> {
        let request = Uuid::new_v5(&request, route.identity.as_bytes());
        let found = optional(client.get().set_project(&self.networks.project).set_route(&route.id).send().await, "compare the static route before deletion")?;
        found.and_then(|found| found.id).is_some_and(|id| id.to_string() == route.identity).ok_or_else(|| refused(&route.id, "the static route changed before deletion"))?;
        let answer = client.delete().set_project(&self.networks.project).set_route(&route.id).set_request_id(request.to_string()).with_idempotency(true).send().await;
        let submitted = self.networks.submitted(Location::Global, &route.id, request, answer, "delete the prior static route")?;
        self.settled(client, change, submitted).await
    }

    async fn settled(&self, client: &client::Routes, change: RouteChange<'_>, (operation, finished): (Operation, bool)) -> Result<Outcome<Option<Route>>, ProviderError> {
        let pending = Outcome::pending(&change.destination.to_string(), operation);
        if !finished {
            return Ok(pending);
        }
        let observed = self.candidates(client).await.ok().map(|mut candidates| candidates.remove(&change.destination).unwrap_or_default());
        Ok(match (observed.as_deref(), change.next_hop) {
            (Some([]), None) => Outcome::Ready(None),
            (Some([only]), Some(_)) if only.route.ready && only.route.next_hop.as_ref() == change.next_hop => Outcome::Ready(Some(only.route.clone())),
            _ => pending,
        })
    }

    async fn resume(&self, route: &str, request: Uuid) -> Result<Outcome<Option<Route>>, ProviderError> {
        let operations = self.networks.client.open(async |credentials| client::GlobalOperations::builder().with_credentials(credentials).build().await).await?;
        let id = request.to_string();
        let target = format!("projects/{}/global/routes/{route}", self.networks.project);
        let found = operations
            .list()
            .set_project(&self.networks.project)
            .set_filter(format!("clientOperationId = {id:?}"))
            .by_item()
            .into_stream()
            .try_filter(|operation| ready(operation.client_operation_id.as_ref() == Some(&id) && operation.target_link.as_deref().is_some_and(|link| resource_path(link) == target)))
            .try_collect::<Vec<_>>()
            .await
            .map_err(ProviderError::sdk(PROVIDER, "find the static route's operation"))?;
        let operation = found.into_iter().at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, route))?.ok_or_else(|| missing(route).unconfirmed())?;
        match self.networks.submitted(Location::Global, route, request, Ok(operation), "find the static route's operation")? {
            (operation, false) => Ok(Outcome::pending(route, operation)),
            (_, true) => Err(refused(route, "the operation finished before the route became ready")),
        }
    }

    // --- [NETWORK_TAGS]

    pub(super) async fn attachment(&self, machines: &[Machine<'_>]) -> Result<Option<TableAttachment>, ProviderError> {
        let client = self.instances().await?;
        let tagged = join_all(machines.iter().map(async |machine| self.tags(&client, *machine).await.map(|(tags, _)| tags.items.contains(&self.tag)))).await;
        let tagged = tagged.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(tagged.contains(&true).then(|| TableAttachment { table: self.tag.clone(), identity: self.subnet.clone(), ready: !tagged.contains(&false) }))
    }

    pub(super) async fn attach(&self, machines: &[Machine<'_>], request: Uuid) -> Result<Outcome<TableAttachment>, ProviderError> {
        let client = self.instances().await?;
        for &machine in machines {
            let (tags, zone) = self.tags(&client, machine).await?;
            if tags.items.contains(&self.tag) {
                continue;
            }
            let fingerprint = tags.fingerprint.ok_or_else(|| missing(machine.id))?;
            let request = Uuid::new_v5(&request, machine.identity.as_bytes());
            let answer = client
                .set_tags()
                .set_project(&self.networks.project)
                .set_zone(zone)
                .set_instance(machine.id)
                .set_request_id(request.to_string())
                .with_idempotency(true)
                .set_body(Tags::new().set_fingerprint(fingerprint).set_items(tags.items.into_iter().chain([self.tag.clone()])))
                .send()
                .await;
            let (operation, _) = self.networks.submitted(Location::Zone(zone.to_owned()), machine.id, request, answer, "set the subnet's network tag")?;
            return Ok(Outcome::pending(machine.id, operation));
        }
        Ok(Outcome::Ready(TableAttachment { table: self.tag.clone(), identity: self.subnet.clone(), ready: true }))
    }

    async fn tags<'machine>(&self, client: &client::Instances, machine: Machine<'machine>) -> Result<(Tags, &'machine str), ProviderError> {
        let (instance, zone) = self.instance(client, machine).await?;
        self.interface(&instance, &self.subnet, machine)?;
        Ok((instance.tags.ok_or_else(|| missing(machine.id))?, zone))
    }

    // --- [NEXT_HOPS]

    pub(super) async fn next_hop(&self, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<NextHop, ProviderError> {
        let prefix = gateway_prefix(PROVIDER, &self.subnet, machine, gateway, destination)?;
        let (instance, _) = self.instance(&self.instances().await?, machine).await?;
        (instance.can_ip_forward == Some(true)).ok_or_else(|| refused(machine.id, "the VM was not configured with IP forwarding"))?;
        (instance.status == Some(Status::Running)).ok_or_else(|| refused(machine.id, "the gateway VM is not running"))?;
        let interface = self.interface(&instance, &gateway.id, machine)?;
        let address = match prefix {
            IpNet::V4(_) => interface.network_ip.as_deref(),
            IpNet::V6(_) => interface.ipv_6_address.as_deref(),
        };
        let address: IpAddr = address.ok_or_else(|| missing(machine.id))?.parse().map_err(ProviderError::sdk(PROVIDER, "decode the gateway address"))?;
        prefix.contains(&address).ok_or_else(|| refused(machine.id, "the gateway IP does not belong to this subnet"))?;
        Ok(NextHop::Address(address))
    }

    async fn instance<'machine>(&self, client: &client::Instances, machine: Machine<'machine>) -> Result<(Instance, &'machine str), ProviderError> {
        let zone = machine.zone.ok_or_else(|| refused(machine.id, "a VM is identified within its zone"))?;
        let found = client.get().set_project(&self.networks.project).set_zone(zone).set_instance(machine.id).send().await.map_err(ProviderError::sdk(PROVIDER, "read the subnet member"))?;
        (found.id.is_some_and(|id| id.to_string() == machine.identity) && found.name.as_deref() == Some(machine.id)).ok_or_else(|| refused(machine.id, "the VM changed since it was recorded"))?;
        Ok((found, zone))
    }

    fn interface<'instance>(&self, instance: &'instance Instance, subnet: &str, machine: Machine<'_>) -> Result<&'instance NetworkInterface, ProviderError> {
        instance
            .network_interfaces
            .iter()
            .filter(|interface| {
                interface.network.as_deref().is_some_and(|link| is_same(PROVIDER, link, &self.network)) && interface.subnetwork.as_deref().is_some_and(|link| is_same(PROVIDER, link, subnet))
            })
            .exactly_one()
            .map_err(|_| refused(machine.id, "one interface in this VPC and subnet is required"))
    }

    // --- [CLIENTS]

    async fn client(&self) -> Result<client::Routes, ProviderError> { self.networks.client.open(async |credentials| client::Routes::builder().with_credentials(credentials).build().await).await }

    async fn instances(&self) -> Result<client::Instances, ProviderError> {
        self.networks.client.open(async |credentials| client::Instances::builder().with_credentials(credentials).build().await).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn selected(group: &[Candidate]) -> Vec<Route> {
    match group {
        [first, second] if first.route.managed && second.route.managed => vec![Route { ready: false, ..first.route.clone() }],
        group => group.iter().map(|candidate| candidate.route.clone()).collect(),
    }
}
