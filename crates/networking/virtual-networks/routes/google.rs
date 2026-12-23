use core::net::IpAddr;

use async_trait::async_trait;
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
use zirbana_accounts::compute_engine::{Location, resource_path};
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{Machine, NextHop, Route, RouteProvider, RouteTable, TableAttachment, TableIdentity, gateway_prefix};
use crate::networks::google::{Networks, PROVIDER, missing, refused};
use crate::networks::{Network, NetworkProvider};
use crate::outcome::Outcome;

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_PRIORITY: u32 = 1_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct SubnetRoutes {
    pub networks: Networks,
    pub network: String,
    pub subnet: String,
    pub owner: String,
    pub tag: String,
}

#[async_trait(?Send)]
impl RouteProvider for SubnetRoutes {
    fn provider(&self) -> Provider { PROVIDER }

    fn subnet(&self) -> &str { &self.subnet }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.networks.status(operation).await }

    async fn read(&self) -> Result<RouteTable, ProviderError> {
        let groups = self.candidates().await?.into_iter().map(|(route, _)| (route.destination, route)).into_group_map();
        let routes = groups.into_values().flat_map(|group| match group.as_slice() {
            [first, second] if first.managed && second.managed => vec![Route { ready: false, ..first.clone() }],
            _ => group,
        });
        Ok(RouteTable { routes: routes.collect(), ..RouteTable::default() })
    }

    // --- [ROUTES]

    async fn put(&self, _: Option<&TableIdentity>, _: Option<&Route>, destination: IpNet, next_hop: &NextHop, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let NextHop::Address(address) = next_hop else { return Err(self.refused("a static route needs the address of its next hop")) };
        let held = self.candidates().await?.into_iter().filter(|(route, _)| route.destination == destination).collect::<Vec<_>>();
        let (replacements, replaced): (Vec<_>, Vec<_>) = held.iter().partition(|(route, _)| route.next_hop.as_ref() == Some(next_hop));
        match (replacements.as_slice(), replaced.as_slice()) {
            ([(replacement, _)], [(previous, _)]) if replacement.ready => self.delete(previous, request).await,
            ([], [] | [_]) => {
                let priority = if replaced.first().is_some_and(|(_, priority)| *priority == DEFAULT_PRIORITY) { DEFAULT_PRIORITY - 1 } else { DEFAULT_PRIORITY };
                let body = model::Route::new()
                    .set_name(format!("{}{:.20}", self.name_prefix(destination), request.simple().to_string()))
                    .set_description(&self.owner)
                    .set_network(&self.network)
                    .set_dest_range(destination.to_string())
                    .set_tags([&self.tag])
                    .set_next_hop_ip(address.to_string())
                    .set_priority(priority);
                let call = self.routes().await?.insert().set_project(&self.networks.project).set_request_id(request.to_string()).with_idempotency(true).set_body(body);
                self.networks.submitted(&Location::Global, call.send().await, "create a static route")
            }
            _ => Err(self.refused("the static routes of this destination are not ready or have more than one next hop")),
        }
        .map(Some)
    }

    async fn remove(&self, _: Option<&TableIdentity>, route: &Route, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.delete(route, request).await.map(Some) }

    // --- [NETWORK_TAGS]

    async fn attachment(&self, _: &RouteTable, machines: &[Machine<'_>]) -> Result<Option<TableAttachment>, ProviderError> {
        let tagged = join_all(machines.iter().map(async |machine| self.member(*machine).await.map(|(instance, _)| instance.tags.is_some_and(|tags| tags.items.contains(&self.tag))))).await;
        let tagged = tagged.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(tagged.contains(&true).then(|| self.tagged(!tagged.contains(&false))))
    }

    async fn attach(&self, _: Option<&TableIdentity>, machines: &[Machine<'_>], request: Uuid) -> Result<Outcome<TableAttachment>, ProviderError> {
        for &machine in machines {
            let (instance, zone) = self.member(machine).await?;
            let tags = instance.tags.ok_or_else(|| missing(machine.id))?;
            if tags.items.contains(&self.tag) {
                continue;
            }
            let body = Tags::new().set_or_clear_fingerprint(tags.fingerprint).set_items(tags.items.into_iter().chain([self.tag.clone()]));
            let call = self.instances().await?.set_tags().set_project(&self.networks.project).set_zone(zone).set_instance(machine.id).set_body(body);
            let answer = call.set_request_id(Uuid::new_v5(&request, machine.identity.as_bytes()).to_string()).with_idempotency(true).send().await;
            let operation = self.networks.submitted(&Location::Zone(zone.to_owned()), answer, "set the subnet's network tag")?;
            return Ok(Outcome::Pending { resource: machine.id.to_owned(), operation });
        }
        Ok(Outcome::Ready(self.tagged(true)))
    }

    // --- [NEXT_HOPS]

    async fn next_hop(&self, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<NextHop, ProviderError> {
        let prefix = gateway_prefix(self, machine, gateway, destination)?;
        let (instance, _) = self.instance(machine).await?;
        (instance.can_ip_forward == Some(true) && instance.status == Some(Status::Running)).ok_or_else(|| refused(machine.id, "the gateway VM must run and be created with IP forwarding"))?;
        let interface = Self::interface(&instance, &gateway.id, machine)?;
        let address = if prefix.addr().is_ipv4() { interface.network_ip.as_deref() } else { interface.ipv_6_address.as_deref() };
        let address: IpAddr = address.ok_or_else(|| missing(machine.id))?.parse().map_err(ProviderError::sdk(PROVIDER, "decode the gateway address"))?;
        prefix.contains(&address).then_some(NextHop::Address(address)).ok_or_else(|| refused(machine.id, "the gateway IP does not belong to this subnet"))
    }
}

impl SubnetRoutes {
    async fn candidates(&self) -> Result<Vec<(Route, u32)>, ProviderError> {
        let call = self.routes().await?.list().set_project(&self.networks.project);
        let listed = call.by_item().into_stream().try_collect::<Vec<_>>().await.map_err(ProviderError::sdk(PROVIDER, "list VPC routes"))?;
        let of_subnet = listed.into_iter().filter(|native| {
            native.network.as_deref().is_some_and(|link| resource_path(link) == self.network) && (native.tags.contains(&self.tag) || native.description.as_ref() == Some(&self.owner))
        });
        let candidates = of_subnet.map(|native| self.candidate(native)).collect::<Result<Vec<_>, _>>()?;
        Ok(candidates.into_iter().sorted_by(|(left, first), (right, second)| (!left.ready, first, &left.id).cmp(&(!right.ready, second, &right.id))).collect())
    }

    fn candidate(&self, native: model::Route) -> Result<(Route, u32), ProviderError> {
        let destination = native.dest_range.as_deref().ok_or_else(|| missing(&self.owner))?.parse().map_err(ProviderError::sdk(PROVIDER, "decode a route's range"))?;
        let (id, identity) = native.name.zip(native.id).ok_or_else(|| missing(&self.owner))?;
        let managed = id.starts_with(&self.name_prefix(destination)) && native.description.as_ref() == Some(&self.owner) && native.tags == [self.tag.as_str()];
        let ready = native.route_status.is_none_or(|status| status == RouteStatus::Active) && native.route_type.is_none_or(|kind| kind == RouteType::Static) && native.warnings.is_empty();
        let next_hop = native.next_hop_ip.map(|address| address.parse().map(NextHop::Address)).transpose().map_err(ProviderError::sdk(PROVIDER, "decode a route's next hop address"))?;
        let route = Route { destination, id, identity: identity.to_string(), revision: native.creation_timestamp, next_hop, managed, ready };
        Ok((route, native.priority.unwrap_or(DEFAULT_PRIORITY)))
    }

    async fn delete(&self, route: &Route, request: Uuid) -> Result<Operation, ProviderError> {
        let request = Uuid::new_v5(&request, route.identity.as_bytes()).to_string();
        let answer = self.routes().await?.delete().set_project(&self.networks.project).set_route(&route.id).set_request_id(request).with_idempotency(true).send().await;
        self.networks.submitted(&Location::Global, answer, "delete the static route")
    }

    fn name_prefix(&self, destination: IpNet) -> String { format!("rt-{}-", Uuid::new_v5(&Uuid::NAMESPACE_URL, format!("{}/{destination}", self.owner).as_bytes()).simple()) }

    fn tagged(&self, ready: bool) -> TableAttachment { TableAttachment { identity: self.subnet.clone(), table: self.tag.clone(), ready } }

    async fn member<'machine>(&self, machine: Machine<'machine>) -> Result<(Instance, &'machine str), ProviderError> {
        let (instance, zone) = self.instance(machine).await?;
        Self::interface(&instance, &self.subnet, machine)?;
        Ok((instance, zone))
    }

    async fn instance<'machine>(&self, machine: Machine<'machine>) -> Result<(Instance, &'machine str), ProviderError> {
        let zone = machine.zone.ok_or_else(|| refused(machine.id, "a VM is identified within its zone"))?;
        let answer = self.instances().await?.get().set_project(&self.networks.project).set_zone(zone).set_instance(machine.id).send().await;
        let found = answer.map_err(ProviderError::sdk(PROVIDER, "read the subnet member"))?;
        found.id.is_some_and(|id| id.to_string() == machine.identity).then_some((found, zone)).ok_or_else(|| refused(machine.id, "the VM changed since it was recorded"))
    }

    fn interface<'instance>(instance: &'instance Instance, subnet: &str, machine: Machine<'_>) -> Result<&'instance NetworkInterface, ProviderError> {
        let matching = instance.network_interfaces.iter().filter(|interface| interface.subnetwork.as_deref().is_some_and(|link| resource_path(link) == subnet));
        matching.exactly_one().map_err(|_| refused(machine.id, "one interface in this subnet is required"))
    }

    async fn routes(&self) -> Result<client::Routes, ProviderError> { self.networks.client.open(async |credentials| client::Routes::builder().with_credentials(credentials).build().await).await }

    async fn instances(&self) -> Result<client::Instances, ProviderError> {
        self.networks.client.open(async |credentials| client::Instances::builder().with_credentials(credentials).build().await).await
    }
}
