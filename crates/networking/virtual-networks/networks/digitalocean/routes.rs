use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::{Either, Itertools};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{CONCURRENT_READS, Discovery, MutationBatch, Observation, Operation, Owner, ProviderError, Refusal, Resource, Submission, Supplier, SyncStatus, present};

use super::{PROVIDER, next_hop_from_urn};
use crate::resources::{IpForwarding, IpForwardingRequest, NextHop, Route, RouteTable, RouteTableRequest, Subnet};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RouteResponse {
    id: String,
    destination_cidr: IpNet,
    target_urns: Vec<String>,
    modifiable: Option<bool>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<RouteTable> for Team {
    fn list(&self) -> Discovery<'_, RouteTable> {
        let tables = Supplier::<Subnet>::list(self).map_ok(async |subnet| {
            let found = table(self, &subnet.observed.network, &subnet.identity.id, None).await;
            found.map(|found| Observation { location: subnet.location, ..found })
        });
        tables.try_buffered(CONCURRENT_READS).boxed()
    }

    async fn find_order(&self, wanted: &RouteTableRequest<'_>, owner: Uuid) -> Result<Option<Observation<RouteTable>>, ProviderError> {
        let found = table(self, wanted.network, wanted.subnet, Some((owner, wanted))).await?;
        Ok(Some(found).filter(|found| found.owner.is_some() || RouteTable::compare(found, wanted, PROVIDER, ()).status() == SyncStatus::Synced))
    }

    async fn create(&self, wanted: RouteTableRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let found = table(self, wanted.network, wanted.subnet, Some((owner, &wanted))).await?;
        Supplier::<RouteTable>::apply(self, &found, &wanted, owner).await.map(|operation| Submission::new(wanted.subnet, operation))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<RouteTable>, wanted: &RouteTableRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let table = &found.observed;
        let path = ["vpcs", wanted.network, "subnets", wanted.subnet, "routes"];
        let writes = wanted.routes.iter().map(async |(destination, hop)| {
            let target = match hop {
                Some(NextHop::Machine(id)) => Some(format!("do:droplet:{id}")),
                Some(NextHop::NatGateway(id)) => Some(format!("do:nat_gateway:{id}")),
                Some(_) => return Err(PROVIDER.refuse(wanted.subnet, Refusal::Unsupported("a route needs a machine or NAT gateway"))),
                None => None,
            };
            let leads = |route: &Route| route.destination == *destination && route.next_hop == *hop;
            match (table.at(*destination), target) {
                (route, Some(_)) if route.map_or_else(|| table.inherited.iter().any(leads), leads) => Ok(()),
                (Some(route), Some(target)) => self.client.submit(Method::PATCH, path.into_iter().chain([route.id.as_str()]), Some(&json!({ "target_urns": [target] }))).await,
                (None, Some(target)) => self.client.submit(Method::POST, path, Some(&json!({ "destination_cidr": destination, "target_urns": [target] }))).await,
                (Some(route), None) => self.client.delete(path.into_iter().chain([route.id.as_str()])).await,
                (None, None) => Ok(()),
            }
            .map(|()| None)
        });
        MutationBatch::default().then(writes).await.map(|sent| sent.operation)
    }

    async fn delete(&self, found: &Observation<RouteTable>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owned = found.observed.routes.iter().filter(|route| route.owned);
        let withdrawn = owned.map(async |route| self.client.delete(["vpcs", &found.observed.network, "subnets", &found.identity.id, "routes", &route.id]).await.map(|()| None));
        MutationBatch::default().then(withdrawn).await.map(|sent| sent.operation)
    }
}

async fn table(team: &Team, network: &str, subnet: &str, asked: Option<(Uuid, &RouteTableRequest<'_>)>) -> Result<Observation<RouteTable>, ProviderError> {
    let read = |RouteResponse { id, destination_cidr: destination, target_urns, modifiable }: RouteResponse| {
        let is_own = modifiable == Some(true);
        let owned = is_own && asked.is_some_and(|(_, wanted)| wanted.routes.contains_key(&destination));
        let route = Route { destination, id, next_hop: target_urns.iter().exactly_one().ok().and_then(|urn| next_hop_from_urn(urn)), owned, ready: true };
        if is_own { Either::Left(route) } else { Either::Right(route) }
    };
    let natives = present(team.client.list(["vpcs", network, "subnets", subnet, "routes"], []).await)?.unwrap_or_default();
    let (routes, inherited): (BTreeSet<_>, BTreeSet<_>) = natives.into_iter().partition_map(read);
    let owner = asked.filter(|_| routes.iter().any(|route| route.owned)).map(|(owner, _)| Owner::Request(owner));
    Ok(Observation::new(subnet, subnet, owner, true, RouteTable { network: network.to_owned(), subnets: [subnet.to_owned()].into(), routes, inherited }))
}

#[async_trait]
impl Supplier<IpForwarding> for Team {
    fn list(&self) -> Discovery<'_, IpForwarding> { stream::empty().boxed() }

    async fn find_order(&self, IpForwardingRequest { network, machine, .. }: &IpForwardingRequest<'_>, _: Uuid) -> Result<Option<Observation<IpForwarding>>, ProviderError> {
        let id = &machine.identity.id;
        let forwarding = IpForwarding { network: (*network).to_owned(), enabled: true, next_hops: BTreeSet::from([NextHop::Machine(id.clone())]) };
        Ok(Some(Observation::new(id, &machine.identity.immutable, None, true, forwarding)))
    }
}
