use async_trait::async_trait;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{Machine, NextHop, Route, RouteProvider, RouteTable, TableIdentity};
use crate::networks::digitalocean::{Networks, PROVIDER, refused};
use crate::networks::{Network, NetworkProvider};

// --- [VALUES] --------------------------------------------------------------------------

const MACHINE: &str = "do:droplet:";

const NAT_GATEWAY: &str = "do:nat_gateway:";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Native {
    id: String,
    destination_cidr: Ipv4Net,
    target_urns: Vec<String>,
    modifiable: Option<bool>,
}

impl From<Native> for Route {
    fn from(native: Native) -> Self {
        let next_hop = native.target_urns.iter().exactly_one().ok().and_then(|urn| {
            let machine = urn.strip_prefix(MACHINE).map(|id| NextHop::Machine(id.to_owned()));
            machine.or_else(|| urn.strip_prefix(NAT_GATEWAY).map(|id| NextHop::NatGateway(id.to_owned())))
        });
        Self { destination: native.destination_cidr.into(), id: native.id.clone(), identity: native.id, revision: None, next_hop, managed: native.modifiable == Some(true), ready: true }
    }
}

#[derive(Debug)]
pub(crate) struct SubnetRoutes {
    pub networks: Networks,
    pub network: String,
    pub subnet: String,
}

#[async_trait(?Send)]
impl RouteProvider for SubnetRoutes {
    fn provider(&self) -> Provider { PROVIDER }

    fn subnet(&self) -> &str { &self.subnet }

    fn repeats_creation(&self) -> bool { false }

    fn attaches(&self) -> bool { false }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.networks.status(operation).await }

    async fn read(&self) -> Result<RouteTable, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            routes: Vec<Native>,
        }
        let listed = self.networks.client.list(self.path(), [], |page: Listing| page.routes).await?;
        let (routes, inherited) = listed.into_iter().map(Route::from).partition(|route| route.managed);
        Ok(RouteTable { routes, inherited, ..RouteTable::default() })
    }

    async fn put(&self, _: Option<&TableIdentity>, current: Option<&Route>, destination: IpNet, next_hop: &NextHop, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let target = match next_hop {
            NextHop::Machine(id) => format!("{MACHINE}{id}"),
            NextHop::NatGateway(id) => format!("{NAT_GATEWAY}{id}"),
            NextHop::Address(_) | NextHop::Interface(_) | NextHop::Peering(_) => return Err(self.refused("a route needs a machine or NAT gateway")),
        };
        let client = &self.networks.client;
        match current {
            Some(route) => client.write::<IgnoredAny>(Method::PATCH, self.path().into_iter().chain([route.id.as_str()]), &json!({ "target_urns": [target] })).await,
            None => client.write(Method::POST, self.path(), &json!({ "destination_cidr": destination, "target_urns": [target] })).await,
        }
        .map(|_| None)
    }

    async fn remove(&self, _: Option<&TableIdentity>, route: &Route, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.networks.client.delete(self.path().into_iter().chain([route.id.as_str()])).await.map(|()| None)
    }

    async fn next_hop(&self, machine: Machine<'_>, gateway: &Network, _: IpNet) -> Result<NextHop, ProviderError> {
        (gateway.id == self.subnet).then(|| NextHop::Machine(machine.id.to_owned())).ok_or_else(|| refused(machine.id, "the gateway must sit in the subnet it routes"))
    }
}

impl SubnetRoutes {
    const fn path(&self) -> [&str; 5] { ["vpcs", self.network.as_str(), "subnets", self.subnet.as_str(), "routes"] }
}
