use core::num::NonZero;
use core::str::FromStr;
use std::collections::BTreeSet;

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use uuid::Uuid;

use super::Instance;
use crate::account::{Accounts, Provider};
use crate::digitalocean::Api;
use crate::errors::{VendorsError, sdk};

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
    #[serde(alias = "vpc", alias = "vpc_subnet", alias = "vpc_nat_gateway", alias = "route", alias = "firewall", alias = "vpc_peering")]
    resource: T,
}

#[derive(Deserialize)]
struct Page<T> {
    #[serde(alias = "vpcs", alias = "vpc_subnets", alias = "vpc_nat_gateways", alias = "routes", alias = "firewalls", alias = "vpc_peerings")]
    items: Vec<T>,
}

#[derive(Serialize)]
struct CreateSubnet<'name> {
    name: &'name str,
    ip_range: Ipv4Net,
}

pub struct Account(Api);

// --- [NETWORKS] ------------------------------------------------------------------------

pub(super) async fn observe(accounts: &Accounts, region: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, VendorsError> {
    let api = Account::connect(accounts, owner)?;
    let vpc = match existing {
        Some(id) => {
            let expected = parse_id(id)?;
            let key = expected.to_string();
            selected(expected, api.read::<Network>(["vpcs", &key]).await?, |vpc| vpc.id)?
        }
        None => {
            let networks = api.list::<Network>(["vpcs"]).await?;
            let found = unique(owner, networks.into_iter().filter(|vpc| vpc.name == owner))?;
            match found {
                Some(vpc) if vpc.description.as_deref().and_then(|value| value.lines().next()) != Some(owner) => return Err(refuse(owner, "the matching name belongs to a different owner")),
                found => found,
            }
        }
    };
    vpc.map(|vpc| instance(region, &vpc.region, vpc.id, vpc.ip_range)).transpose()
}

pub(super) async fn create(accounts: &Accounts, region: &str, owner: &str, block: Ipv4Net, attempt: Uuid) -> Result<Instance, VendorsError> {
    let api = Account::connect(accounts, owner)?;
    let body = serde_json::json!({ "name": owner, "description": format!("{owner}\n{attempt}"), "region": region, "ip_range": block });
    let created: Network = api.write(Method::POST, ["vpcs"], &body).await?;
    instance(region, &created.region, created.id, created.ip_range).map_err(VendorsError::unconfirmed)
}

// --- [SUBNETS] -------------------------------------------------------------------------

pub(super) async fn subnet(accounts: &Accounts, region: &str, parent: &str, owner: &str, existing: Option<&str>, inherited: Option<IpNet>) -> Result<Option<Instance>, VendorsError> {
    let api = Account::connect(accounts, owner)?;
    let parent = parse_id(parent)?.to_string();
    let path = ["vpcs", parent.as_str(), "subnets"];
    let subnet = match existing {
        Some(id) => {
            let expected = parse_id(id)?;
            let key = expected.to_string();
            selected(expected, api.read::<Network>(path.into_iter().chain([key.as_str()])).await?, |subnet| subnet.id)?
        }
        None => {
            let subnets = api.list::<Network>(path).await?;
            unique(
                owner,
                subnets.into_iter().filter(|subnet| match inherited {
                    Some(prefix) => subnet.ip_range == prefix && subnet.default != Some(false),
                    None =>
                        subnet.name == owner
                            || subnet.name.strip_prefix(owner).and_then(|name| name.strip_prefix('-')).is_some_and(|suffix| suffix.len() == 20 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())),
                }),
            )?
        }
    };
    subnet.map(|subnet| instance(region, &subnet.region, subnet.id, subnet.ip_range)).transpose()
}

pub(super) async fn create_subnet(accounts: &Accounts, region: &str, parent: &str, owner: &str, range: Ipv4Net, attempt: Uuid) -> Result<Instance, VendorsError> {
    let api = Account::connect(accounts, owner)?;
    let parent = parse_id(parent)?.to_string();
    let suffix = attempt.simple().to_string();
    let name = format!("{owner}-{suffix:.20}");
    let body = CreateSubnet { name: &name, ip_range: range };
    let created: Network = api.write(Method::POST, ["vpcs", &parent, "subnets"], &body).await?;
    instance(region, &created.region, created.id, created.ip_range).map_err(VendorsError::unconfirmed)
}

pub(super) async fn retire(accounts: &Accounts, parent: Option<&str>, id: &str) -> Result<(), VendorsError> {
    let api = Account::connect(accounts, id)?;
    let id = parse_id(id)?.to_string();
    let parent = parent.map(parse_id).transpose()?.map(|parent| parent.to_string());
    match parent.as_deref() {
        Some(parent) => api.remove(["vpcs", parent, "subnets", &id]).await,
        None => api.remove(["vpcs", &id]).await,
    }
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
    api: Account,
    vpc: &'account str,
    subnet: &'account str,
}

impl core::fmt::Debug for SubnetRoutes<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_struct(stringify!(SubnetRoutes)).field("vpc", &self.vpc).field("subnet", &self.subnet).finish_non_exhaustive() }
}

impl<'account> SubnetRoutes<'account> {
    pub fn digitalocean(accounts: &Accounts, vpc: &'account str, subnet: &'account str) -> Result<Self, VendorsError> {
        let api = Account::connect(accounts, subnet)?;
        parse_id(vpc)?;
        parse_id(subnet)?;
        Ok(Self { api, vpc, subnet })
    }

    pub async fn observe(&self) -> Result<BTreeSet<Route>, VendorsError> { Ok(self.api.list(self.path()).await?.into_iter().collect()) }

    pub async fn create(&self, destination: Ipv4Net, targets: &BTreeSet<RouteTarget>) -> Result<Route, VendorsError> {
        let created: Route = self.api.write(Method::POST, self.path(), &RouteSpec { destination_cidr: Some(destination), target_urns: targets }).await?;
        let id = created.id;
        (created.destination_cidr == destination.trunc() && created.target_urns == *targets)
            .then_some(created)
            .ok_or_else(|| refuse(&id.to_string(), "the created route does not match the request").unconfirmed())
    }

    pub async fn replace(&self, route: &Route, targets: &BTreeSet<RouteTarget>) -> Result<Route, VendorsError> {
        let route_id = writable(route)?;
        let updated: Route = self.api.write(Method::PATCH, self.path().into_iter().chain([route_id.as_str()]), &RouteSpec { destination_cidr: None, target_urns: targets }).await?;
        (updated.id == route.id && updated.destination_cidr == route.destination_cidr && updated.target_urns == *targets)
            .then_some(updated)
            .ok_or_else(|| refuse(&route_id, "the updated route does not match the request").unconfirmed())
    }

    pub async fn retire(&self, route: &Route) -> Result<(), VendorsError> {
        let route_id = writable(route)?;
        self.api.remove(self.path().into_iter().chain([route_id.as_str()])).await
    }

    const fn path(&self) -> [&str; 5] { ["vpcs", self.vpc, "subnets", self.subnet, "routes"] }
}

fn writable(route: &Route) -> Result<String, VendorsError> {
    (route.modifiable == Some(true)).then(|| route.id.to_string()).ok_or_else(|| refuse(&route.id.to_string(), "the provider has not marked the route writable"))
}

// --- [TRANSPORT] -----------------------------------------------------------------------

impl core::fmt::Debug for Account {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_struct(stringify!(Account)).finish_non_exhaustive() }
}

impl Account {
    pub fn connect(accounts: &Accounts, target: &str) -> Result<Self, VendorsError> { accounts.digitalocean(target).map(Self) }

    async fn read<'path, T: DeserializeOwned>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Option<T>, VendorsError> {
        Ok(self.0.find::<Observed<T>>(path).await?.map(|found| found.resource))
    }

    async fn write<'path, T: DeserializeOwned>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<T, VendorsError> {
        Ok(self.0.write::<Observed<T>>(method, path, body).await?.resource)
    }

    async fn list<'path, T: DeserializeOwned>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Vec<T>, VendorsError> { self.0.list(path, [], |page: Page<T>| page.items).await }

    async fn remove<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<(), VendorsError> { self.0.remove(path).await }
}

fn instance(expected: &str, region: &str, id: Uuid, range: IpNet) -> Result<Instance, VendorsError> {
    (region == expected).ok_or_else(|| refuse(&id.to_string(), "the resource belongs to another region"))?;
    let identity = id.to_string();
    Ok(Instance { id: identity.clone(), identity, revision: None, prefixes: core::iter::once(range).collect(), ready: true })
}

fn refuse(resource: &str, reason: &'static str) -> VendorsError { VendorsError::Configuration { provider: Provider::Digitalocean, resource: resource.to_owned(), reason } }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod firewall;
mod nat;
mod peering;

pub use firewall::{Firewall, FirewallPeers, FirewallPolicy, FirewallRule, FirewallStatus};
pub use nat::{NatAttachment, NatGateway, NatPlacement, NatRequest, NatState, NatTimeouts};
pub use peering::{Peering, PeeringState};

fn missing(resource: impl core::fmt::Display) -> VendorsError { VendorsError::Incomplete { provider: Provider::Digitalocean, resource: resource.to_string() } }

fn parse_id(id: &str) -> Result<Uuid, VendorsError> { id.parse().map_err(sdk(Provider::Digitalocean, "decode network identity")) }

fn selected<T>(expected: Uuid, observed: Option<T>, identity: impl FnOnce(&T) -> Uuid) -> Result<Option<T>, VendorsError> {
    observed.map(|observed| (identity(&observed) == expected).then_some(observed).ok_or_else(|| missing(expected))).transpose()
}

fn unique<T>(resource: impl core::fmt::Display, items: impl Iterator<Item = T>) -> Result<Option<T>, VendorsError> {
    items.at_most_one().map_err(|_| VendorsError::Ambiguous { provider: Provider::Digitalocean, resource: resource.to_string() })
}
