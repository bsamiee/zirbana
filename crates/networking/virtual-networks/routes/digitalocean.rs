use core::num::NonZero;
use core::str::FromStr;
use std::collections::BTreeSet;

use ipnet::Ipv4Net;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Client;

use crate::networks::digitalocean::{parse_id, refused};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Target {
    #[display("do:droplet:{_0}")]
    Droplet(NonZero<u64>),
    #[display("do:nat_gateway:{_0}")]
    NatGateway(Uuid),
    #[display("{_0}")]
    Other(String),
}

impl FromStr for Target {
    type Err = !;

    fn from_str(urn: &str) -> Result<Self, Self::Err> {
        Ok(match urn.strip_prefix("do:").and_then(|target| target.split_once(':')) {
            Some(("droplet", id)) if let Ok(id) = id.parse() => Self::Droplet(id),
            Some(("nat_gateway", id)) if let Ok(id) = id.parse() => Self::NatGateway(id),
            _ => Self::Other(urn.to_owned()),
        })
    }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Route {
    pub id: Uuid,
    #[serde(rename = "destination_cidr")]
    pub destination: Ipv4Net,
    #[serde(rename = "target_urns")]
    #[serde_as(as = "BTreeSet<DisplayFromStr>")]
    pub targets: BTreeSet<Target>,
    pub modifiable: Option<bool>,
}

#[serde_as]
#[derive(Serialize)]
struct Body<'targets> {
    #[serde(skip_serializing_if = "Option::is_none")]
    destination_cidr: Option<Ipv4Net>,
    #[serde_as(as = "BTreeSet<DisplayFromStr>")]
    target_urns: &'targets BTreeSet<Target>,
}

#[derive(Deserialize)]
struct Single {
    route: Route,
}

#[derive(Debug)]
pub struct Routes {
    client: Client,
    network: String,
    subnet: String,
}

impl Routes {
    pub fn new(client: Client, network: &str, subnet: &str) -> Result<Self, ProviderError> { Ok(Self { client, network: parse_id(network)?.to_string(), subnet: parse_id(subnet)?.to_string() }) }

    pub async fn list(&self) -> Result<BTreeSet<Route>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            routes: Vec<Route>,
        }
        Ok(self.client.list(self.path(), [], |page: Listing| page.routes).await?.into_iter().collect())
    }

    pub async fn create(&self, destination: Ipv4Net, targets: &BTreeSet<Target>) -> Result<Route, ProviderError> {
        let Single { route } = self.client.write(Method::POST, self.path(), &Body { destination_cidr: Some(destination), target_urns: targets }).await?;
        if route.destination == destination.trunc() && route.targets == *targets { Ok(route) } else { Err(refused(route.id, "the created route does not match the request").unconfirmed()) }
    }

    pub async fn update(&self, route: &Route, targets: &BTreeSet<Target>) -> Result<Route, ProviderError> {
        let id = modifiable(route)?;
        let Single { route: updated } = self.client.write(Method::PATCH, self.path().into_iter().chain([id.as_str()]), &Body { destination_cidr: None, target_urns: targets }).await?;
        if (updated.id, updated.destination, &updated.targets) == (route.id, route.destination, targets) {
            Ok(updated)
        } else {
            Err(refused(id, "the updated route does not match the request").unconfirmed())
        }
    }

    pub async fn delete(&self, route: &Route) -> Result<(), ProviderError> { self.client.delete(self.path().into_iter().chain([modifiable(route)?.as_str()])).await }

    const fn path(&self) -> [&str; 5] { ["vpcs", self.network.as_str(), "subnets", self.subnet.as_str(), "routes"] }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn modifiable(route: &Route) -> Result<String, ProviderError> {
    if route.modifiable == Some(true) { Ok(route.id.to_string()) } else { Err(refused(route.id, "the provider has not marked the route modifiable")) }
}
