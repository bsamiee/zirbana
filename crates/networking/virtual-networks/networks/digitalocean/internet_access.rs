use core::net::IpAddr;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::{join, join_all};
use ipnet::IpNet;
use itertools::{Itertools, iproduct};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::network_tag;
use zirbana_accounts::{Operation, Progress, ProviderError};

use super::{DROPLET, Networks, PROVIDER, refused, unique};
use crate::internet_access::{IngressProvider, IngressRule, InternetAccess};
use crate::networks::{Network, NetworkSpec};

// --- [VALUES] --------------------------------------------------------------------------

const PATH: &str = "firewalls";

const EVERY_PORT: &str = "0";

const PROTOCOLS: [&str; 3] = ["icmp", "tcp", "udp"];

const PRIVATE: [&str; 3] = ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"];

const EVERYWHERE: [&str; 2] = ["0.0.0.0/0", "::/0"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Traffic {
    protocol: String,
    ports: String,
    peer: IpNet,
}

impl Traffic {
    fn admitted(&self) -> Option<IngressRule> { Some(IngressRule { protocol: self.protocol.parse().ok()?, port: self.ports.parse().ok().filter(|port| *port != 0)?, source: self.peer }) }
}

impl From<&IngressRule> for Traffic {
    fn from(IngressRule { protocol, port, source }: &IngressRule) -> Self { Self { protocol: protocol.to_string(), ports: port.to_string(), peer: *source } }
}

#[derive(Deserialize)]
struct Rule {
    protocol: String,
    ports: Option<String>,
    action: Option<String>,
    #[serde(alias = "destinations", alias = "sources")]
    peers: Peers,
}

#[serde_as]
#[derive(Deserialize)]
struct Peers {
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    addresses: Vec<String>,
    #[serde(flatten)]
    resources: Map<String, Value>,
}

impl Rule {
    fn traffic(&self) -> Option<impl Iterator<Item = Traffic>> {
        let names_resources = self.peers.resources.values().any(|named| named.as_array().is_some_and(|named| !named.is_empty()));
        let peers = self.peers.addresses.iter().map(|text| text.parse().or_else(|_| text.parse::<IpAddr>().map(IpNet::from)).ok()).collect::<Option<Vec<_>>>()?;
        let ports = self.ports.as_deref().unwrap_or(EVERY_PORT);
        (!names_resources && self.action.as_deref().is_none_or(|action| action == "allow"))
            .then(|| peers.into_iter().map(move |peer| Traffic { protocol: self.protocol.clone(), ports: ports.to_owned(), peer }))
    }
}

#[serde_as]
#[derive(Deserialize)]
struct Firewall {
    id: String,
    name: String,
    status: String,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    droplet_ids: BTreeSet<u64>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    tags: BTreeSet<String>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    inbound_rules: Vec<Rule>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    outbound_rules: Vec<Rule>,
}

#[derive(Deserialize)]
struct Single {
    firewall: Firewall,
}

#[derive(Deserialize)]
struct Droplet {
    id: u64,
    tags: BTreeSet<String>,
}

struct Observation {
    held: Option<Firewall>,
    others: Vec<Firewall>,
    exposed: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl IngressProvider for Networks {
    async fn internet_access(&self, network: &Network, _: &NetworkSpec, owner: &str) -> Result<InternetAccess, ProviderError> {
        let Observation { held, others, exposed } = self.observe(network, owner).await?;
        let private = every(PRIVATE)?;
        let inbound = held.as_ref().and_then(|firewall| traffic(&firewall.inbound_rules)).unwrap_or_default();
        let public = inbound.difference(&private).map(Traffic::admitted).collect::<Option<BTreeSet<_>>>();
        let is_applied = held.as_ref().is_some_and(|firewall| firewall.status == "succeeded" && inbound.is_superset(&private));
        let sends = held.as_ref().and_then(|firewall| traffic(&firewall.outbound_rules)) == Some(every(EVERYWHERE)?);
        let unmanaged = others.iter().flat_map(|firewall| &firewall.inbound_rules).filter_map(Rule::traffic).flatten();
        Ok(InternetAccess {
            ready: is_applied && sends && public.is_some() && exposed.is_empty(),
            ingress: public.unwrap_or_default(),
            unmanaged: unmanaged.filter_map(|allowed| allowed.admitted()).collect(),
        })
    }

    async fn open(&self, network: &Network, _: &NetworkSpec, ingress: &BTreeSet<IngressRule>, owner: &str, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Observation { held, exposed, .. } = self.observe(network, owner).await?;
        let tag = network_tag(&network.id);
        if held.is_none() || !exposed.is_empty() {
            self.client.tag(&tag, "droplet", exposed.iter().map(String::as_str)).await?;
        }
        let inbound = every(PRIVATE)?.into_iter().chain(ingress.iter().map(Traffic::from)).collect::<BTreeSet<_>>();
        let outbound = every(EVERYWHERE)?;
        let body = json!({ "name": owner, "tags": [tag], "inbound_rules": rules(&inbound, "sources"), "outbound_rules": rules(&outbound, "destinations") });
        let matches = |firewall: &Firewall| firewall.status != "failed" && (traffic(&firewall.inbound_rules), traffic(&firewall.outbound_rules)) == (Some(inbound), Some(outbound));
        let firewall = match held {
            Some(firewall) if matches(&firewall) => firewall,
            Some(firewall) => self.client.write::<Single>(Method::PUT, [PATH, &firewall.id], &body).await?.firewall,
            None => self.client.write::<Single>(Method::POST, [PATH], &body).await?.firewall,
        };
        Ok((firewall.status != "succeeded" || !exposed.is_empty()).then(|| Operation::new(PROVIDER, firewall.id.into())))
    }

    async fn close(&self, network: &Network, owner: &str, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self.observe(network, owner).await?.held {
            Some(firewall) => self.client.delete([PATH, &firewall.id]).await.map(|()| None),
            None => Ok(None),
        }
    }
}

impl Networks {
    pub(super) async fn firewall_progress(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let id = operation.receipt::<String>(PROVIDER)?;
        match self.client.find::<Single>([PATH, &id]).await?.map(|found| found.firewall.status).as_deref() {
            None => Ok(Progress::Expired),
            Some("succeeded") => Ok(Progress::Finished),
            Some("waiting") => Ok(Progress::Pending),
            Some(_) => Err(refused(id, "the firewall did not reach its Droplets")),
        }
    }

    async fn observe(&self, network: &Network, owner: &str) -> Result<Observation, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            firewalls: Vec<Firewall>,
        }

        let (listed, droplets) = join(self.client.list([PATH], [], |page: Listing| page.firewalls), self.droplets(network)).await;
        let (listed, droplets) = (listed?, droplets?);
        let tag = network_tag(&network.id);
        let (named, others): (Vec<_>, Vec<_>) = listed.into_iter().partition(|firewall| firewall.name == owner);
        let held = unique(owner, named.into_iter())?;
        held.as_ref().is_none_or(|firewall| firewall.tags.contains(&tag)).ok_or_else(|| refused(owner, "the firewall with the matching name has another owner"))?;
        let applies = |firewall: &Firewall| {
            firewall.status == "succeeded"
                && (firewall.tags.contains(&tag) || !droplets.is_empty() && droplets.iter().all(|droplet| firewall.droplet_ids.contains(&droplet.id) || !firewall.tags.is_disjoint(&droplet.tags)))
        };
        Ok(Observation {
            held,
            others: others.into_iter().filter(applies).collect(),
            exposed: droplets.iter().filter(|droplet| !droplet.tags.contains(&tag)).map(|droplet| droplet.id.to_string()).collect(),
        })
    }

    async fn droplets(&self, network: &Network) -> Result<Vec<Droplet>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            members: Vec<Member>,
        }
        #[derive(Deserialize)]
        struct Member {
            urn: String,
        }
        #[derive(Deserialize)]
        struct Answer {
            droplet: Droplet,
        }

        let members = self.client.list(["vpcs", &network.id, "members"], [("resource_type", "droplet")], |page: Listing| page.members).await?;
        let found = join_all(members.iter().filter_map(|member| member.urn.strip_prefix(DROPLET)).map(async |id| self.client.find::<Answer>(["droplets", id]).await)).await;
        found.into_iter().filter_map(Result::transpose).map_ok(|answer| answer.droplet).collect()
    }
}

fn every<const N: usize>(peers: [&str; N]) -> Result<BTreeSet<Traffic>, ProviderError> {
    let peers = peers.into_iter().map(str::parse).collect::<Result<Vec<IpNet>, _>>().map_err(ProviderError::sdk(PROVIDER, "read an address range"))?;
    Ok(iproduct!(PROTOCOLS, peers).map(|(protocol, peer)| Traffic { protocol: protocol.to_owned(), ports: EVERY_PORT.to_owned(), peer }).collect())
}

fn traffic(rules: &[Rule]) -> Option<BTreeSet<Traffic>> { rules.iter().map(Rule::traffic).collect::<Option<Vec<_>>>().map(|allowed| allowed.into_iter().flatten().collect()) }

fn rules(allowed: &BTreeSet<Traffic>, peers: &str) -> Vec<Value> {
    let by_port = allowed.iter().map(|Traffic { protocol, ports, peer }| ((protocol, ports), peer)).into_group_map();
    by_port.into_iter().sorted().map(|((protocol, ports), addresses)| json!({ "protocol": protocol, "ports": ports, peers: { "addresses": addresses } })).collect()
}
