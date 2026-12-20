use core::num::NonZero;
use core::str::FromStr;
use std::collections::BTreeSet;

use futures::{TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use uuid::Uuid;

use super::{Error, Instance};
use crate::account::{Accounts, Provider};
use crate::error::{Call, VendorsError, sdk};
use crate::http::{client, exchange, pages, requested};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Network {
    id: Uuid,
    name: String,
    region: String,
    ip_range: IpNet,
    description: Option<String>,
    default: Option<bool>,
}

#[derive(Deserialize)]
struct Observed<T> {
    #[serde(alias = "vpc", alias = "vpc_subnet", alias = "vpc_nat_gateway", alias = "route", alias = "firewall")]
    resource: T,
}

#[derive(Deserialize)]
struct Page<T> {
    #[serde(alias = "vpcs", alias = "vpc_subnets", alias = "vpc_nat_gateways", alias = "routes")]
    items: Vec<T>,
    #[serde(default)]
    links: Links,
}

#[derive(Default, Deserialize)]
struct Links {
    pages: Option<NextPage>,
}

#[derive(Deserialize)]
struct NextPage {
    next: Option<String>,
}

impl Links {
    fn next(&mut self) -> Option<String> { self.pages.as_mut()?.next.take() }
}

#[derive(Serialize)]
struct CreateSubnet<'name> {
    name: &'name str,
    ip_range: Ipv4Net,
}

pub struct Account<'token> {
    client: Client,
    token: &'token str,
}

// --- [NETWORKS] ------------------------------------------------------------------------

pub(super) async fn observe(accounts: &Accounts<'_>, region: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, Error> {
    let api = Account::connect(accounts, owner)?;
    let vpc = match existing {
        Some(id) => selected(id, api.read::<Network>(["vpcs", id]).await?, |vpc| vpc.id)?,
        None => {
            let networks = api.list::<Network>(["vpcs"]).await?;
            let found = unique(owner, networks.into_iter().filter(|vpc| vpc.name == owner))?;
            match found {
                Some(vpc) if vpc.description.as_deref() != Some(owner) => return Err(refuse(owner, "the matching name belongs to a different owner")),
                found => found,
            }
        }
    };
    vpc.map(|vpc| instance(region, vpc.region, vpc.id, vpc.ip_range)).transpose()
}

pub(super) async fn create(accounts: &Accounts<'_>, region: &str, owner: &str, block: Ipv4Net) -> Result<Instance, Error> {
    let api = Account::connect(accounts, owner)?;
    let parse = || sdk(Provider::Digitalocean, "encode the VPC name and description");
    let body = rsdo::types::VpcsCreateBody { name: owner.parse().map_err(parse())?, description: Some(owner.parse().map_err(parse())?), region: region.to_owned(), ip_range: Some(block.to_string()) };
    let created: Network = api.write(Method::POST, ["vpcs"], &body).await?;
    instance(region, created.region, created.id, created.ip_range)
}

// --- [SUBNETS] -------------------------------------------------------------------------

pub(super) async fn subnet(accounts: &Accounts<'_>, region: &str, parent: &str, owner: &str, existing: Option<&str>, inherited: Option<IpNet>) -> Result<Option<Instance>, Error> {
    let api = Account::connect(accounts, owner)?;
    let path = ["vpcs", parent, "subnets"];
    let subnet = match existing {
        Some(id) => selected(id, api.read::<Network>(path.into_iter().chain([id])).await?, |subnet| subnet.id)?,
        None => {
            let subnets = api.list::<Network>(path).await?;
            unique(
                owner,
                subnets.into_iter().filter(|subnet| match inherited {
                    Some(prefix) => subnet.ip_range == prefix && subnet.default != Some(false),
                    None => subnet.name == owner,
                }),
            )?
        }
    };
    subnet.map(|subnet| instance(region, subnet.region, subnet.id, subnet.ip_range)).transpose()
}

pub(super) async fn create_subnet(accounts: &Accounts<'_>, region: &str, parent: &str, owner: &str, range: Ipv4Net) -> Result<Instance, Error> {
    let api = Account::connect(accounts, owner)?;
    let body = CreateSubnet { name: owner, ip_range: range };
    let created: Network = api.write(Method::POST, ["vpcs", parent, "subnets"], &body).await?;
    instance(region, created.region, created.id, created.ip_range)
}

// --- [ROUTES] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum RouteTarget {
    #[display("do:droplet:{_0}")]
    Droplet(NonZero<u64>),
    #[display("do:nat_gateway:{_0}")]
    NatGateway(Uuid),
    #[display("{_0}")]
    Other(String),
}

impl FromStr for RouteTarget {
    type Err = core::convert::Infallible;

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
    pub destination_cidr: Ipv4Net,
    #[serde_as(as = "BTreeSet<DisplayFromStr>")]
    pub target_urns: BTreeSet<RouteTarget>,
    pub modifiable: Option<bool>,
}

#[serde_as]
#[derive(Serialize)]
struct RouteSpec<'targets> {
    #[serde(skip_serializing_if = "Option::is_none")]
    destination_cidr: Option<Ipv4Net>,
    #[serde_as(as = "BTreeSet<DisplayFromStr>")]
    target_urns: &'targets BTreeSet<RouteTarget>,
}

pub struct SubnetRoutes<'account> {
    api: Account<'account>,
    vpc: &'account str,
    subnet: &'account str,
}

impl core::fmt::Debug for SubnetRoutes<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_struct(stringify!(SubnetRoutes)).field("vpc", &self.vpc).field("subnet", &self.subnet).finish_non_exhaustive() }
}

impl<'account> SubnetRoutes<'account> {
    pub fn digitalocean(accounts: &Accounts<'account>, vpc: &'account str, subnet: &'account str) -> Result<Self, Error> { Ok(Self { api: Account::connect(accounts, subnet)?, vpc, subnet }) }

    pub async fn observe(&self) -> Result<BTreeSet<Route>, Error> { Ok(self.api.list(self.path()).await?.into_iter().collect()) }

    pub async fn create(&self, destination: Ipv4Net, targets: &BTreeSet<RouteTarget>) -> Result<Route, Error> {
        self.api.write(Method::POST, self.path(), &RouteSpec { destination_cidr: Some(destination), target_urns: targets }).await.map_err(Error::from)
    }

    pub async fn replace(&self, route: &Route, targets: &BTreeSet<RouteTarget>) -> Result<Route, Error> {
        let route_id = writable(route)?;
        self.api.write(Method::PATCH, self.path().into_iter().chain([route_id.as_str()]), &RouteSpec { destination_cidr: None, target_urns: targets }).await.map_err(Error::from)
    }

    pub async fn retire(&self, route: &Route) -> Result<(), Error> {
        let route_id = writable(route)?;
        self.api.remove(self.path().into_iter().chain([route_id.as_str()])).await
    }

    fn path(&self) -> [&str; 5] { ["vpcs", self.vpc, "subnets", self.subnet, "routes"] }
}

fn writable(route: &Route) -> Result<String, Error> {
    (route.modifiable == Some(true)).then(|| route.id.to_string()).ok_or_else(|| refuse(&route.id.to_string(), "the provider has not marked the route writable"))
}

// --- [TRANSPORT] -----------------------------------------------------------------------

impl core::fmt::Debug for Account<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_struct(stringify!(Account)).finish_non_exhaustive() }
}

impl<'token> Account<'token> {
    pub fn connect(accounts: &Accounts<'token>, target: &str) -> Result<Self, VendorsError> {
        Ok(Self { client: client()?, token: accounts.token(zirbana_document::provider::digitalocean::CREDENTIAL, target)? })
    }

    pub fn native(&self) -> Result<rsdo::Client, VendorsError> { crate::digitalocean::account(self.token) }

    fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<RequestBuilder, VendorsError> {
        Ok(self.client.request(method, endpoint(path)?).bearer_auth(self.token))
    }

    async fn read<'path, T: DeserializeOwned>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Option<T>, VendorsError> {
        match requested::<Observed<T>>(Provider::Digitalocean, self.request(Method::GET, path)?).await {
            Ok(observed) => Ok(Some(observed.resource)),
            Err(VendorsError::Answered { status: StatusCode::NOT_FOUND, .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn write<'path, T: DeserializeOwned>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<T, VendorsError> {
        Ok(requested::<Observed<T>>(Provider::Digitalocean, self.request(method, path)?.json(body)).await?.resource)
    }

    async fn list<'path, T: DeserializeOwned>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Vec<T>, VendorsError> {
        pages::<Page<T>>(Provider::Digitalocean, &self.client, Some(self.token), endpoint(path)?, |page| page.links.next())
            .map_ok(|page| stream::iter(page.items.into_iter().map(Ok)))
            .try_flatten()
            .try_collect()
            .await
    }

    async fn remove<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<(), Error> {
        let url = endpoint(path)?;
        let call = Call::request(Provider::Digitalocean, &url);
        match exchange(&call, self.client.delete(url).bearer_auth(self.token)).await? {
            (StatusCode::ACCEPTED | StatusCode::NO_CONTENT | StatusCode::NOT_FOUND, _) => Ok(()),
            (status, body) => Err(VendorsError::Answered { call, status, body: String::from_utf8_lossy(&body).into_owned() }.into()),
        }
    }
}

fn endpoint<'path>(path: impl IntoIterator<Item = &'path str>) -> Result<Url, VendorsError> {
    let mut url = Url::parse("https://api.digitalocean.com/v2/").map_err(sdk(Provider::Digitalocean, "address the network API"))?;
    url.path_segments_mut().map_err(|()| sdk(Provider::Digitalocean, "address the network API")("expected a hierarchical URL"))?.pop_if_empty().extend(path);
    Ok(url)
}

fn instance(expected: &str, region: String, id: Uuid, range: IpNet) -> Result<Instance, Error> {
    (region == expected).ok_or_else(|| refuse(&id.to_string(), "the resource belongs to another region"))?;
    let id = id.to_string();
    Ok(Instance { identity: id.clone(), id, prefixes: std::iter::once(range).collect(), ready: true })
}

fn refuse(resource: &str, reason: &'static str) -> Error { Error::Configuration { provider: Provider::Digitalocean, resource: resource.to_owned(), reason } }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod firewall;
mod nat;
mod peering;

pub use firewall::FirewallPolicy;
pub use nat::{NatAttachment, NatGateway, NatPlacement, NatRequest, NatTimeouts};
pub use peering::{Peering, PeeringState};

fn missing(resource: impl core::fmt::Display) -> Error { Error::Incomplete { provider: Provider::Digitalocean, resource: resource.to_string() } }

fn selected<T>(id: &str, observed: Option<T>, identity: impl FnOnce(&T) -> Uuid) -> Result<Option<T>, Error> {
    let expected = id.parse::<Uuid>().map_err(sdk(Provider::Digitalocean, "decode network identity"))?;
    match observed {
        Some(observed) if identity(&observed) != expected => Err(missing(id)),
        observed => Ok(observed),
    }
}

fn unique<T>(resource: impl core::fmt::Display, items: impl Iterator<Item = T>) -> Result<Option<T>, Error> {
    items.at_most_one().map_err(|_| Error::Ambiguous { provider: Provider::Digitalocean, resource: resource.to_string() })
}
