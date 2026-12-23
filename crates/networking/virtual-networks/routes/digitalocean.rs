use core::future::{Ready, ready};

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Machine, NextHop, Route, RouteChange, RouteTable, TableIdentity};
use crate::networks::Network;
use crate::networks::digitalocean::refused;
use crate::operations::Outcome;

// --- [VALUES] --------------------------------------------------------------------------

const MACHINE: &str = "do:droplet:";

const NAT_GATEWAY: &str = "do:nat_gateway:";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Single {
    route: Native,
}

#[derive(Deserialize)]
struct Native {
    id: Uuid,
    destination_cidr: Ipv4Net,
    target_urns: Vec<String>,
    modifiable: Option<bool>,
}

impl From<Native> for Route {
    fn from(native: Native) -> Self {
        let next_hop = native.target_urns.into_iter().exactly_one().ok().and_then(|urn| match (urn.strip_prefix(MACHINE), urn.strip_prefix(NAT_GATEWAY)) {
            (Some(id), _) => Some(NextHop::Machine(id.to_owned())),
            (None, Some(id)) => Some(NextHop::NatGateway(id.to_owned())),
            (None, None) => None,
        });
        let id = native.id.to_string();
        Self { destination: native.destination_cidr.into(), id: id.clone(), identity: id, revision: None, next_hop, managed: native.modifiable == Some(true), ready: true }
    }
}

#[derive(Serialize)]
struct Body {
    #[serde(skip_serializing_if = "Option::is_none")]
    destination_cidr: Option<Ipv4Net>,
    target_urns: [String; 1],
}

#[derive(Debug)]
pub struct Routes {
    pub client: Client,
    pub network: String,
    pub subnet: String,
}

impl Routes {
    pub async fn read(&self) -> Result<RouteTable, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            routes: Vec<Native>,
        }
        let listed = self.client.list(self.path(), [], |page: Listing| page.routes).await?;
        let (routes, inherited) = listed.into_iter().map(Route::from).partition(|route| route.managed);
        Ok(RouteTable { routes, inherited, ..RouteTable::default() })
    }

    pub(super) async fn update(&self, _: Option<&TableIdentity>, RouteChange { destination, next_hop, previous }: RouteChange<'_>, _: Uuid) -> Result<Outcome<Option<Route>>, ProviderError> {
        let current = self.find(destination).await?;
        (current.as_ref() == previous).ok_or_else(|| refused(&self.subnet, "the route changed before the request"))?;
        let Some(next_hop) = next_hop else {
            if let Some(route) = current {
                self.client.delete(self.path().into_iter().chain([route.id.as_str()])).await?;
            }
            return self.find(destination).await.map(Outcome::Ready).map_err(ProviderError::unconfirmed);
        };
        let target_urns = match next_hop {
            NextHop::Machine(id) => [format!("{MACHINE}{id}")],
            NextHop::NatGateway(id) => [format!("{NAT_GATEWAY}{id}")],
            NextHop::Address(_) | NextHop::Interface(_) | NextHop::Peering(_) => return Err(refused(&self.subnet, "a route needs a machine or NAT gateway")),
        };
        let written = match (&current, destination) {
            (Some(route), _) if route.next_hop.as_ref() == Some(next_hop) => return Ok(Outcome::Ready(current)),
            (Some(route), _) => self.client.write::<Single>(Method::PATCH, self.path().into_iter().chain([route.id.as_str()]), &Body { destination_cidr: None, target_urns }).await,
            (None, IpNet::V4(range)) => self.client.write(Method::POST, self.path(), &Body { destination_cidr: Some(range), target_urns }).await,
            (None, IpNet::V6(_)) => return Err(refused(&self.subnet, "a route needs an IPv4 range")),
        };
        let route = Route::from(written?.route);
        let is_expected = current.is_none_or(|current| current.id == route.id) && route.destination == destination.trunc() && route.next_hop.as_ref() == Some(next_hop);
        if is_expected { Ok(Outcome::Ready(Some(route))) } else { Err(refused(&route.id, "the written route does not match the request").unconfirmed()) }
    }

    pub(super) fn next_hop(&self, machine: Machine<'_>, gateway: &Network, _: IpNet) -> Ready<Result<NextHop, ProviderError>> {
        ready((gateway.id == self.subnet).then(|| NextHop::Machine(machine.id.to_owned())).ok_or_else(|| refused(machine.id, "the gateway must sit in the subnet it routes")))
    }

    async fn find(&self, destination: IpNet) -> Result<Option<Route>, ProviderError> {
        let held = self.read().await?.routes.into_iter().filter(|route| route.destination == destination);
        held.at_most_one().map_err(|_| ProviderError::ambiguous(Provider::Digitalocean, destination))
    }

    const fn path(&self) -> [&str; 5] { ["vpcs", self.network.as_str(), "subnets", self.subnet.as_str(), "routes"] }
}
