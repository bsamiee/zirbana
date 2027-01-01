use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::{Either, Itertools};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{PROVIDER, Team};
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Mutations, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Resource, Scope, Submission, Supplier, SyncStatus, present,
};

use super::next_hop_from_urn;
use crate::resources::{IpForwarding, IpForwardingRequest, NextHop, Route, RouteChange, RouteTable, RouteTableRequest, Subnet};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RouteResponse {
    id: String,
    destination_cidr: IpNet,
    target_urns: Vec<String>,
    modifiable: Option<bool>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTE_TABLES]

#[async_trait]
impl Supplier<RouteTable> for Team {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, RouteTable> {
        let tables = Supplier::<Subnet>::list(self).map_ok(async |subnet| {
            let found = table(self, &subnet.observed.network, &subnet.identity.id, None).await;
            found.map(|found| Observation { location: subnet.location, ..found })
        });
        tables.try_buffered(self.limits().concurrency.get()).boxed()
    }

    async fn find_order(&self, wanted: &RouteTableRequest<'_>, owner: Uuid) -> Result<Option<Observation<RouteTable>>, ProviderError> {
        let found = table(self, wanted.network, wanted.subnet, Some((owner, wanted))).await?;
        Ok(Some(found).filter(|found| found.owner.is_some() || RouteTable::compare(found, wanted, ()).status() == SyncStatus::Synced))
    }

    async fn create(&self, wanted: RouteTableRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let found = table(self, wanted.network, wanted.subnet, Some((owner, &wanted))).await?;
        Supplier::<RouteTable>::apply(self, &found, &wanted, owner).await.map(|operation| Submission::new(wanted.subnet, operation))
    }

    async fn apply(&self, found: &Observation<RouteTable>, request: &RouteTableRequest<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let path = ["vpcs", request.network, "subnets", request.subnet, "routes"];
        let target = |next_hop: &NextHop| match next_hop {
            NextHop::Machine(id) => Ok([format!("do:droplet:{id}")]),
            NextHop::NatGateway(id) => Ok([format!("do:nat_gateway:{id}")]),
            NextHop::Address(_) | NextHop::Interface(_) | NextHop::InternetGateway(_) | NextHop::Peering(_) =>
                Err(PROVIDER.refuse(request.subnet, Refusal::Unsupported("a route needs a machine or NAT gateway"))),
        };
        let writes = found.observed.changes(request).map(async |change| match change {
            RouteChange::Write { destination, next_hop, former: None } =>
                self.client.submit(Method::POST, path, Some(&json!({ "destination_cidr": destination, "target_urns": target(next_hop)? }))).await,
            RouteChange::Write { next_hop, former: Some(route), .. } =>
                self.client.submit(Method::PATCH, path.into_iter().chain([route.id.as_str()]), Some(&json!({ "target_urns": target(next_hop)? }))).await,
            RouteChange::Delete(route) => self.client.delete(path.into_iter().chain([route.id.as_str()])).await,
        });
        Mutations::new().then(writes).await
    }

    async fn delete(&self, found: &Observation<RouteTable>, _: Uuid) -> Result<Operation, ProviderError> {
        let owned = found.observed.routes.iter().filter(|route| route.owned);
        Mutations::new().then(owned.map(|route| self.client.delete(["vpcs", &found.observed.network, "subnets", &found.identity.id, "routes", &route.id]))).await
    }
}

async fn table(team: &Team, network: &str, subnet: &str, asked: Option<(Uuid, &RouteTableRequest<'_>)>) -> Result<Observation<RouteTable>, ProviderError> {
    let read = |RouteResponse { id, destination_cidr: destination, target_urns, modifiable }: RouteResponse| {
        let is_own = modifiable == Some(true);
        let owned = is_own && asked.is_some_and(|(_, wanted)| wanted.names(&destination));
        let route = Route { destination, id, next_hop: target_urns.iter().exactly_one().ok().and_then(|urn| next_hop_from_urn(urn)), owned, ready: true };
        if is_own { Either::Left(route) } else { Either::Right(route) }
    };
    let natives = present(team.client.list(["vpcs", network, "subnets", subnet, "routes"], []).await)?.unwrap_or_default();
    let (routes, inherited): (BTreeSet<_>, BTreeSet<_>) = natives.into_iter().partition_map(read);
    let owner = asked.filter(|_| routes.iter().any(|route| route.owned)).map(|(owner, _)| Owner::Request(owner));
    Ok(Observation::new(subnet, subnet, owner, Condition::Ready, RouteTable { network: network.to_owned(), subnets: [subnet.to_owned()].into(), routes, inherited }))
}

// --- [IP_FORWARDING]

#[async_trait]
impl Supplier<IpForwarding> for Team {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Unrecorded, idempotency: Idempotency::Name } }
    fn list(&self) -> Discovery<'_, IpForwarding> { stream::empty().boxed() }

    async fn find_order(&self, IpForwardingRequest { network, machine, .. }: &IpForwardingRequest<'_>, _: Uuid) -> Result<Option<Observation<IpForwarding>>, ProviderError> {
        let id = &machine.identity.id;
        let forwarding = IpForwarding { network: (*network).to_owned(), enabled: true, marked: false, next_hops: BTreeSet::from([NextHop::Machine(id.clone())]) };
        Ok(Some(Observation::new(id, &machine.identity.immutable, None, Condition::Ready, forwarding)))
    }
}
