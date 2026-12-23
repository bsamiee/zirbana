use core::{fmt, iter};

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Lookup, Network, NetworkSpec, SubnetSpec, ipv4};
use crate::operations::{Operation, Outcome};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Networks {
    pub client: Client,
    pub region: String,
}

impl Networks {
    // --- [NETWORKS]

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            vpcs: Vec<Vpc>,
        }

        let found = match lookup {
            Lookup::Id(id) => {
                let id = parse_id(id)?;
                identified(id, self.client.find::<Single>(["vpcs", &id.to_string()]).await?.map(|answer| answer.vpc), |vpc| vpc.id)?
            }
            Lookup::Owner(owner) => {
                let listed = self.client.list(["vpcs"], [], |page: Listing| page.vpcs).await?;
                let found = unique(owner, listed.into_iter().filter(|vpc| vpc.name == owner))?;
                found
                    .as_ref()
                    .is_none_or(|vpc| vpc.description.as_deref().and_then(|text| text.lines().next()) == Some(owner))
                    .ok_or_else(|| refused(owner, "the matching name belongs to a different owner"))?;
                found
            }
        };
        found.map(|vpc| self.network(&vpc)).transpose()
    }

    pub async fn create(&self, spec: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        let body = serde_json::json!({ "name": owner, "description": format!("{owner}\n{request}"), "region": self.region, "ip_range": default_prefix(spec)? });
        let created: Single = self.client.write(Method::POST, ["vpcs"], &body).await?;
        self.network(&created.vpc).map(Outcome::Ready).map_err(ProviderError::unconfirmed)
    }

    pub(super) async fn delete(&self, network: &Network, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["vpcs", &parse_id(&network.id)?.to_string()]).await.map(|()| None) }

    // --- [SUBNETS]

    pub async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            vpc_subnets: Vec<Vpc>,
        }

        let parent = parse_id(&spec.parent.id)?.to_string();
        let path = ["vpcs", parent.as_str(), "subnets"];
        let found = match lookup {
            Lookup::Id(id) => {
                let id = parse_id(id)?;
                let answer = self.client.find::<SingleSubnet>(path.into_iter().chain([id.to_string().as_str()])).await?;
                identified(id, answer.map(|answer| answer.vpc_subnet), |subnet| subnet.id)?
            }
            Lookup::Owner(owner) => {
                let is_default = spec.parent.prefixes.contains(&spec.prefix);
                let listed = self.client.list(path, [], |page: Listing| page.vpc_subnets).await?;
                unique(
                    owner,
                    listed.into_iter().filter(|subnet| {
                        if is_default {
                            subnet.ip_range == spec.prefix && subnet.default != Some(false)
                        } else {
                            subnet.name.strip_prefix(owner).and_then(|name| name.strip_prefix('-')).is_some_and(is_request)
                        }
                    }),
                )?
            }
        };
        found.map(|subnet| self.network(&subnet)).transpose()
    }

    pub async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        #[derive(Serialize)]
        struct Body<'subnet> {
            name: &'subnet str,
            ip_range: Ipv4Net,
        }

        (!spec.parent.prefixes.contains(&spec.prefix)).ok_or_else(|| refused(owner, "the network already holds its default subnet"))?;
        let parent = parse_id(&spec.parent.id)?.to_string();
        let body = Body { name: &format!("{owner}-{:.20}", request.simple().to_string()), ip_range: ipv4(PROVIDER, owner, spec.prefix)? };
        let created: SingleSubnet = self.client.write(Method::POST, ["vpcs", &parent, "subnets"], &body).await?;
        self.network(&created.vpc_subnet).map(Outcome::Ready).map_err(ProviderError::unconfirmed)
    }

    pub(super) async fn delete_subnet(&self, spec: &SubnetSpec<'_>, network: &Network, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.delete(["vpcs", &parse_id(&spec.parent.id)?.to_string(), "subnets", &parse_id(&network.id)?.to_string()]).await.map(|()| None)
    }

    fn network(&self, found: &Vpc) -> Result<Network, ProviderError> {
        let id = found.id.to_string();
        (found.region == self.region).ok_or_else(|| refused(&id, "the resource belongs to another region"))?;
        Ok(Network { id: id.clone(), identity: id, revision: None, prefixes: iter::once(found.ip_range).collect(), ready: true })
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
    id: Uuid,
    name: String,
    region: String,
    ip_range: IpNet,
    description: Option<String>,
    default: Option<bool>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn default_prefix(spec: &NetworkSpec) -> Result<Ipv4Net, ProviderError> {
    let ranges = if spec.subnets.is_empty() { &spec.prefixes } else { &spec.subnets };
    ranges
        .iter()
        .filter_map(|range| match range {
            IpNet::V4(prefix) if (16..=28).contains(&prefix.prefix_len()) && prefix.network().is_private() => Some(*prefix),
            IpNet::V4(_) | IpNet::V6(_) => None,
        })
        .min()
        .ok_or_else(|| ProviderError::configuration(PROVIDER, ranges.iter().format(", "), "the default subnet must use a private IPv4 range between /16 and /28"))
}

fn is_request(suffix: &str) -> bool { suffix.len() == 20 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()) }

pub(crate) fn parse_id(id: &str) -> Result<Uuid, ProviderError> { id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the resource ID")) }

pub(crate) fn identified<T>(expected: Uuid, found: Option<T>, identity: impl FnOnce(&T) -> Uuid) -> Result<Option<T>, ProviderError> {
    found.map(|found| if identity(&found) == expected { Ok(found) } else { Err(missing(expected)) }).transpose()
}

pub(crate) fn unique<T>(resource: impl fmt::Display, found: impl Iterator<Item = T>) -> Result<Option<T>, ProviderError> {
    found.at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, resource))
}

pub(crate) fn missing(resource: impl fmt::Display) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }

pub(crate) fn refused(resource: impl fmt::Display, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
