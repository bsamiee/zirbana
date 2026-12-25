use core::future::ready;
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
use zirbana_accounts::{CONCURRENT_READS, Discovery, Observation, Operation, Owner, ProviderError, Refusal, Submission, Supplier, present};

use super::PROVIDER;
use crate::networks::{each, held};
use crate::resources::{Forwarder, IpForwarding, NextHop, Route, RouteTable, Routing, Subnet};

// --- [VALUES] --------------------------------------------------------------------------

const DROPLET: &str = "do:droplet";

const NAT_GATEWAY: &str = "do:nat_gateway";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Native {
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
            found.map(|found| found.map(|found| Observation { location: subnet.location, ..found }))
        });
        tables.try_buffered(CONCURRENT_READS).try_filter_map(|found| ready(Ok(found))).boxed()
    }

    async fn recover(&self, wanted: &Routing<'_>, owner: Uuid) -> Result<Option<Observation<RouteTable>>, ProviderError> {
        Ok(table(self, wanted.network, wanted.subnet, Some((owner, wanted))).await?.and_then(|found| held(found, wanted, PROVIDER)))
    }

    async fn create(&self, wanted: Routing<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let found = table(self, wanted.network, wanted.subnet, Some((owner, &wanted))).await?.ok_or_else(|| PROVIDER.refuse(wanted.subnet, Refusal::Absent))?;
        Supplier::<RouteTable>::apply(self, &found, &wanted, owner).await.map(|operation| Submission::new(wanted.subnet, operation))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<RouteTable>, wanted: &Routing<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let table = &found.observed;
        let path = ["vpcs", wanted.network, "subnets", wanted.subnet, "routes"];
        let targets = wanted.routes.values().map(|hop| match hop {
            Some(NextHop::Machine(id)) => Ok(Some(format!("{DROPLET}:{id}"))),
            Some(NextHop::NatGateway(id)) => Ok(Some(format!("{NAT_GATEWAY}:{id}"))),
            Some(_) => Err(PROVIDER.refuse(wanted.subnet, Refusal::Unsupported("a route needs a machine or NAT gateway"))),
            None => Ok(None),
        });
        let targets = targets.collect::<Result<Vec<_>, _>>()?;
        let writes = wanted.routes.iter().zip(&targets).map(async |((destination, hop), target)| {
            let leads = |route: &Route| route.destination == *destination && route.next_hop == *hop;
            match (table.at(*destination), target) {
                (route, Some(_)) if route.map_or_else(|| table.inherited.iter().any(leads), leads) => Ok(()),
                (Some(route), Some(target)) => self.client.submit(Method::PATCH, path.into_iter().chain([route.id.as_str()]), Some(&json!({ "target_urns": [target] }))).await,
                (None, Some(target)) => self.client.submit(Method::POST, path, Some(&json!({ "destination_cidr": destination, "target_urns": [target] }))).await,
                (Some(route), None) => self.client.delete(path.into_iter().chain([route.id.as_str()])).await,
                (None, None) => Ok(()),
            }
        });
        each(false, writes).await.map(|_| None)
    }

    async fn delete(&self, found: &Observation<RouteTable>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owned = found.observed.routes.iter().filter(|route| route.owned);
        let withdrawn = owned.map(async |route| self.client.delete(["vpcs", &found.observed.network, "subnets", &found.identity.id, "routes", &route.id]).await);
        each(false, withdrawn).await.map(|_| None)
    }
}

async fn table(team: &Team, network: &str, subnet: &str, asked: Option<(Uuid, &Routing<'_>)>) -> Result<Option<Observation<RouteTable>>, ProviderError> {
    let read = |Native { id, destination_cidr: destination, target_urns, modifiable }: Native| {
        let next_hop = target_urns.iter().exactly_one().ok().and_then(|urn| match urn.rsplit_once(':')? {
            (DROPLET, machine) => Some(NextHop::Machine(machine.to_owned())),
            (NAT_GATEWAY, gateway) => Some(NextHop::NatGateway(gateway.to_owned())),
            _ => None,
        });
        let is_own = modifiable == Some(true);
        let owned = is_own && asked.is_some_and(|(_, wanted)| wanted.routes.contains_key(&destination));
        let route = Route { destination, id, next_hop, owned, ready: true };
        if is_own { Either::Left(route) } else { Either::Right(route) }
    };
    let natives = present(team.client.list(["vpcs", network, "subnets", subnet, "routes"], []).await)?;
    Ok(natives.map(|natives| {
        let (routes, inherited): (BTreeSet<_>, BTreeSet<_>) = natives.into_iter().partition_map(read);
        let owner = asked.filter(|_| routes.iter().any(|route| route.owned)).map(|(owner, _)| Owner::Request(owner));
        Observation::new(subnet, subnet, owner, true, RouteTable { network: network.to_owned(), subnets: [subnet.to_owned()].into(), routes, inherited })
    }))
}

#[async_trait]
impl Supplier<IpForwarding> for Team {
    fn list(&self) -> Discovery<'_, IpForwarding> { stream::empty().boxed() }

    async fn recover(&self, Forwarder { network, machine, .. }: &Forwarder<'_>, _: Uuid) -> Result<Option<Observation<IpForwarding>>, ProviderError> {
        let id = &machine.identity.id;
        let forwarding = IpForwarding { network: (*network).to_owned(), enabled: true, next_hops: BTreeSet::from([NextHop::Machine(id.clone())]) };
        Ok(Some(Observation::new(id, &machine.identity.immutable, None, true, forwarding)))
    }
}
