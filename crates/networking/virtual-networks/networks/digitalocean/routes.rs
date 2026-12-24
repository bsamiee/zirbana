use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Discovery, Observation, Operation, Owner, ProviderError, Refusal, Resource, Standing, Submission, Supplier};

use super::{DROPLET, PROVIDER};
use crate::resources::{Forwarder, IpForwarding, NextHop, Route, RouteTable, Routing, Subnet};

// --- [VALUES] --------------------------------------------------------------------------

const NAT_GATEWAY: &str = "do:nat_gateway:";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct Native {
    id: String,
    destination_cidr: IpNet,
    target_urns: Vec<String>,
    modifiable: Option<bool>,
}

impl From<Native> for Route {
    fn from(native: Native) -> Self {
        let next_hop = native.target_urns.iter().exactly_one().ok().and_then(|urn| {
            let machine = urn.strip_prefix(DROPLET).map(|id| NextHop::Machine(id.to_owned()));
            machine.or_else(|| urn.strip_prefix(NAT_GATEWAY).map(|id| NextHop::NatGateway(id.to_owned())))
        });
        Self { destination: native.destination_cidr, id: native.id, next_hop, owned: false, ready: true }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<RouteTable> for Team {
    fn list(&self) -> Discovery<'_, RouteTable> {
        let tables = Supplier::<Subnet>::list(self).and_then(async |subnet| table(self, &subnet.observed.network, &subnet.identity.id, None).await);
        tables.boxed()
    }

    async fn recover(&self, wanted: &Routing<'_>, owner: Uuid) -> Result<Option<Observation<RouteTable>>, ProviderError> {
        let found = table(self, wanted.network, wanted.subnet, Some((owner, wanted))).await?;
        Ok(Some(found).filter(|found| found.owner.is_some() || RouteTable::compare(found, wanted, PROVIDER) == Standing::Settled))
    }

    async fn create(&self, wanted: Routing<'_>, _: Uuid) -> Result<Submission, ProviderError> { write(self, &BTreeMap::new(), &wanted).await.map(|()| Submission::new(wanted.subnet, None)) }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<RouteTable>, wanted: &Routing<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        write(self, &found.observed.routes.iter().map(|route| (route.destination, route)).collect(), wanted).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<RouteTable>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        for route in found.observed.routes.iter().filter(|route| route.owned) {
            self.client.delete(["vpcs", &found.observed.network, "subnets", &found.identity.id, "routes", &route.id]).await?;
        }
        Ok(None)
    }
}

async fn write(account: &Team, held: &BTreeMap<IpNet, &Route>, Routing { network, subnet, routes, .. }: &Routing<'_>) -> Result<(), ProviderError> {
    let path = ["vpcs", *network, "subnets", *subnet, "routes"];
    for (destination, hop) in routes {
        let target = match hop {
            Some(NextHop::Machine(id)) => Some(format!("{DROPLET}{id}")),
            Some(NextHop::NatGateway(id)) => Some(format!("{NAT_GATEWAY}{id}")),
            Some(_) => return Err(PROVIDER.refuse(subnet, Refusal::Unsupported("a route needs a machine or NAT gateway"))),
            None => None,
        };
        match (held.get(destination), target) {
            (Some(route), Some(_)) if route.next_hop == *hop => {}
            (Some(route), Some(target)) => account.client.submit(Method::PATCH, path.into_iter().chain([route.id.as_str()]), Some(&json!({ "target_urns": [target] }))).await?,
            (None, Some(target)) => account.client.submit(Method::POST, path, Some(&json!({ "destination_cidr": destination, "target_urns": [target] }))).await?,
            (Some(route), None) => account.client.delete(path.into_iter().chain([route.id.as_str()])).await?,
            (None, None) => {}
        }
    }
    Ok(())
}

async fn table(account: &Team, network: &str, subnet: &str, asked: Option<(Uuid, &Routing<'_>)>) -> Result<Observation<RouteTable>, ProviderError> {
    let listed = account.client.list::<Native>(["vpcs", network, "subnets", subnet, "routes"], []).await?;
    let (routes, inherited): (Vec<_>, Vec<_>) = listed.into_iter().partition(|route| route.modifiable == Some(true));
    let marked = |route: Route| Route { owned: asked.is_some_and(|(_, wanted)| wanted.routes.contains_key(&route.destination)), ..route };
    let table = RouteTable {
        network: network.to_owned(),
        subnets: [subnet.to_owned()].into(),
        routes: routes.into_iter().map(Route::from).map(marked).collect(),
        inherited: inherited.into_iter().map(Route::from).collect(),
    };
    let owner = asked.filter(|_| table.routes.iter().any(|route| route.owned)).map(|(owner, _)| Owner::Request(owner));
    Ok(Observation::new(subnet, subnet, owner, true, table))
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
