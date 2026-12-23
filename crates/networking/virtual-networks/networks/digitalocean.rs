use core::any::Any;
use core::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{Lookup, Network, NetworkProvider, NetworkSpec, SubnetSpec};
use crate::nat_gateways::NatGateways;
use crate::outcome::Outcome;
use crate::peerings::{Pair, PeeringProvider};
use crate::routes::RouteProvider;
use crate::routes::digitalocean::SubnetRoutes;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Networks {
    pub client: Client,
    pub region: String,
}

#[async_trait(?Send)]
impl NetworkProvider for Networks {
    fn provider(&self) -> Provider { PROVIDER }

    fn matches(&self, spec: &NetworkSpec, network: &Network) -> bool { !network.prefixes.is_empty() && network.prefixes.iter().all(|prefix| spec.prefixes.iter().any(|range| range.contains(prefix))) }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> { default_prefix(spec).map(drop) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }

    // --- [NETWORKS]

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            vpcs: Vec<Vpc>,
        }

        let found = match lookup {
            Lookup::Id(id) => self.client.find::<Single>(["vpcs", id]).await?.map(|answer| answer.vpc),
            Lookup::Owner(owner) => {
                let found = unique(owner, self.client.list(["vpcs"], [], |page: Listing| page.vpcs).await?.into_iter().filter(|vpc| vpc.name == owner))?;
                let is_foreign = found.as_ref().is_some_and(|vpc| vpc.description.as_deref().and_then(|text| text.lines().next()) != Some(owner));
                (!is_foreign).then_some(found).ok_or_else(|| refused(owner, "the network with the matching name has another owner"))?
            }
        };
        found.map(|vpc| self.network(vpc)).transpose()
    }

    async fn create(&self, spec: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        let body = json!({ "name": owner, "description": format!("{owner}\n{request}"), "region": self.region, "ip_range": default_prefix(spec)? });
        let created: Single = self.client.write(Method::POST, ["vpcs"], &body).await?;
        self.network(created.vpc).map(Outcome::Ready).map_err(ProviderError::unconfirmed)
    }

    async fn delete(&self, network: &Network, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["vpcs", &network.id]).await.map(|()| None) }

    // --- [SUBNETS]

    fn is_default_subnet(&self, spec: &SubnetSpec<'_>) -> bool { spec.parent.prefixes.contains(&spec.prefix) }

    async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            vpc_subnets: Vec<Vpc>,
        }

        let path = ["vpcs", spec.parent.id.as_str(), "subnets"];
        let found = match lookup {
            Lookup::Id(id) => self.client.find::<SingleSubnet>(path.into_iter().chain([id])).await?.map(|answer| answer.vpc_subnet),
            Lookup::Owner(owner) => {
                let is_default = self.is_default_subnet(spec);
                let is_owned = |subnet: &Vpc| {
                    if is_default {
                        subnet.ip_range == spec.prefix && subnet.default != Some(false)
                    } else {
                        subnet.name.strip_prefix(owner).and_then(|name| name.strip_prefix('-')).is_some_and(is_request)
                    }
                };
                unique(owner, self.client.list(path, [], |page: Listing| page.vpc_subnets).await?.into_iter().filter(is_owned))?
            }
        };
        found.map(|subnet| self.network(subnet)).transpose()
    }

    async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        (!self.is_default_subnet(spec) && spec.prefix.addr().is_ipv4()).ok_or_else(|| refused(owner, "a subnet needs an IPv4 range apart from the network's default one"))?;
        let body = json!({ "name": format!("{owner}-{:.20}", request.simple().to_string()), "ip_range": spec.prefix });
        let created: SingleSubnet = self.client.write(Method::POST, ["vpcs", &spec.parent.id, "subnets"], &body).await?;
        self.network(created.vpc_subnet).map(Outcome::Ready).map_err(ProviderError::unconfirmed)
    }

    async fn delete_subnet(&self, spec: &SubnetSpec<'_>, subnet: &Network, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.delete(["vpcs", &spec.parent.id, "subnets", &subnet.id]).await.map(|()| None)
    }

    // --- [CAPABILITIES]

    fn filters_traffic(&self) -> bool { false }

    fn nat_gateways(&self) -> Option<NatGateways> { Some(self.clone().into()) }

    fn routes(&self, network: &Network, subnet: &Network, _: &str) -> Arc<dyn RouteProvider> {
        Arc::new(SubnetRoutes { networks: self.clone(), network: network.id.clone(), subnet: subnet.id.clone() })
    }

    fn peering(&self, name: &str, local: &Network, (remote, network): (&dyn Any, &Network)) -> Option<Arc<dyn PeeringProvider>> {
        let sides = [(self.clone(), local.clone()), (remote.downcast_ref::<Self>()?.clone(), network.clone())];
        Some(Arc::new(Pair { sides, name: name.to_owned() }))
    }
}

impl Networks {
    fn network(&self, found: Vpc) -> Result<Network, ProviderError> {
        (found.region == self.region).ok_or_else(|| refused(&found.id, "the resource belongs to another region"))?;
        Ok(Network { id: found.id.clone(), identity: found.id, revision: None, prefixes: [found.ip_range].into(), ready: true })
    }
}

#[derive(Deserialize)]
struct Single {
    vpc: Vpc,
}

#[derive(Deserialize)]
struct SingleSubnet {
    vpc_subnet: Vpc,
}

#[derive(Deserialize)]
struct Vpc {
    id: String,
    name: String,
    region: String,
    ip_range: IpNet,
    description: Option<String>,
    default: Option<bool>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn default_prefix(spec: &NetworkSpec) -> Result<Ipv4Net, ProviderError> {
    let ranges = if spec.subnets.is_empty() { &spec.prefixes } else { &spec.subnets };
    let usable = ranges.iter().filter_map(|range| match range {
        IpNet::V4(prefix) if (16..=28).contains(&prefix.prefix_len()) && prefix.network().is_private() => Some(*prefix),
        IpNet::V4(_) | IpNet::V6(_) => None,
    });
    usable.min().ok_or_else(|| refused(ranges.iter().format(", "), "the default subnet must use a private IPv4 range between /16 and /28"))
}

fn is_request(suffix: &str) -> bool { suffix.len() == 20 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()) }

pub(crate) fn unique<T>(resource: impl fmt::Display, found: impl Iterator<Item = T>) -> Result<Option<T>, ProviderError> {
    found.at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, resource))
}

pub(crate) fn refused(resource: impl fmt::Display, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
