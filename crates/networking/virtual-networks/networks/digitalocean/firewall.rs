use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::join;
use futures::{StreamExt, TryStreamExt};
use ipnet::IpNet;
use itertools::{Itertools, iproduct};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Team, network_tag};
use zirbana_accounts::{Discovery, Observation, Operation, Owner, ProviderError, Refusal, Supplier};

use super::PROVIDER;
use crate::networks::{named, named_owner};
use crate::resources::{self, Firewall, IngressRule, Ports, Protocol};

// --- [VALUES] --------------------------------------------------------------------------

const PATH: &str = "firewalls";

const PRIVATE: [IpNet; 3] =
    [IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 0)), 8), IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(172, 16, 0, 0)), 12), IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(192, 168, 0, 0)), 16)];

const EVERYWHERE: [IpNet; 2] = [IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0), IpNet::new_assert(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Rule {
    protocol: String,
    #[serde(default)]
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
    fn read(&self) -> Result<Vec<IngressRule>, String> {
        let named = self.peers.resources.iter().filter(|(_, named)| named.as_array().is_some_and(|named| !named.is_empty())).collect_vec();
        let protocol = self.protocol.parse().ok().filter(|_| named.is_empty() && self.action.as_deref().is_none_or(|action| action == "allow"));
        let ports = Ports::read(self.ports.as_deref().unwrap_or_default());
        let sources = self.peers.addresses.iter().map(|text| text.parse().or_else(|_| text.parse::<IpAddr>().map(IpNet::from)).ok());
        let rules = sources.map(|source| Some(IngressRule { protocol: protocol?, ports: ports?, source: source? })).collect::<Option<_>>();
        rules.filter(|_| named.is_empty()).ok_or_else(|| {
            let peers = named.iter().map(|(kind, named)| format!("{kind} {named}")).chain(self.peers.addresses.iter().cloned());
            format!("{} {} {} from {}", self.action.as_deref().unwrap_or("allow"), self.protocol, self.ports.as_deref().unwrap_or("0"), peers.format(", "))
        })
    }
}

#[serde_as]
#[derive(Deserialize)]
struct Native {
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

impl Native {
    fn owner(&self) -> Option<Uuid> { named_owner(&self.name)?.request() }

    fn inbound(&self) -> BTreeSet<IngressRule> { self.inbound_rules.iter().filter_map(|rule| rule.read().ok()).flatten().collect() }

    fn rules(&self) -> impl Iterator<Item = (Option<Uuid>, Result<IngressRule, String>)> {
        let (owner, private) = (self.owner(), every(&PRIVATE));
        let decoded = self.inbound_rules.iter().flat_map(|rule| rule.read().map_or_else(|text| vec![Err(text)], |rules| rules.into_iter().map(Ok).collect()));
        decoded.filter(move |rule| owner.is_none() || rule.as_ref().map_or(true, |rule| !private.contains(rule))).map(move |rule| (owner, rule))
    }

    fn stands(&self, tag: &str) -> bool {
        let sent = self.outbound_rules.iter().map(Rule::read).flatten_ok().collect::<Result<BTreeSet<_>, _>>();
        let sends_everywhere = sent.is_ok_and(|sent| sent == every(&EVERYWHERE));
        self.status != "failed" && sends_everywhere && self.inbound().is_superset(&every(&PRIVATE)) && self.tags.contains(tag)
    }
}

#[serde_as]
#[derive(Deserialize)]
struct Droplet {
    id: u64,
    vpc_uuid: Option<String>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    tags: BTreeSet<String>,
}

struct Perimeter {
    own: Option<Native>,
    others: Vec<Native>,
    exposed: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Firewall> for Team {
    fn list(&self) -> Discovery<'_, Firewall> { super::vpcs(self).and_then(async |network| firewall(self, &network, None).await).boxed() }

    async fn recover(&self, wanted: &resources::Perimeter<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> { firewall(self, wanted.network, Some(owner)).await.map(Some) }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Firewall>, wanted: &resources::Perimeter<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (network, held) = (found.identity.id.as_str(), &found.observed);
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(network, "its rules need an owner"))?;
        let Perimeter { own, exposed, .. } = perimeter(self, network, Some(owner)).await?;
        let own = match own {
            Some(own) if held.covers(&wanted.subnets) => own,
            own => {
                let tag = network_tag(network);
                self.client.tag(&tag, "droplet", exposed.iter().map(String::as_str)).await?;
                let inbound = rules(&(&own.as_ref().map_or_default(Native::inbound) | &every(&PRIVATE)), "sources");
                let body = json!({ "name": named(owner), "tags": [&tag], "inbound_rules": inbound, "outbound_rules": rules(&every(&EVERYWHERE), "destinations") });
                match own {
                    Some(own) if own.stands(&tag) => Ok(()),
                    Some(own) => self.client.submit(Method::PUT, [PATH, &own.id], Some(&body)).await,
                    None => self.client.submit(Method::POST, [PATH], Some(&body)).await,
                }?;
                return Ok(None);
            }
        };
        let opened = wanted.open.iter().filter(|rule| !held.admits(rule)).copied().collect::<BTreeSet<_>>();
        opened.iter().all(|rule| rule.protocol != Protocol::Any).ok_or_else(|| PROVIDER.refuse(network, Refusal::Unsupported("a firewall rule names one protocol")))?;
        for (method, changed) in [(Method::POST, opened), (Method::DELETE, &wanted.close & &held.ingress)].into_iter().filter(|(_, changed)| !changed.is_empty()) {
            self.client.submit(method, [PATH, &own.id, "rules"], Some(&json!({ "inbound_rules": rules(&changed, "sources") }))).await?;
        }
        Ok(None)
    }

    async fn delete(&self, found: &Observation<Firewall>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match perimeter(self, &found.identity.id, found.owning_request()).await?.own {
            Some(own) => self.client.delete([PATH, &own.id]).await.map(|()| None),
            None => Ok(None),
        }
    }
}

async fn firewall(account: &Team, network: &str, asked: Option<Uuid>) -> Result<Observation<Firewall>, ProviderError> {
    let (held, subnets) = join(perimeter(account, network, asked), super::subnets(account, network.to_owned()).try_collect::<Vec<_>>()).await;
    let (Perimeter { own, others, exposed }, subnets) = (held?, subnets?);
    let owner = asked.or_else(|| own.as_ref()?.owner());
    let covered = own.as_ref().filter(|own| exposed.is_empty() && own.stands(&network_tag(network)));
    let covered = covered.map(|_| subnets.into_iter().flat_map(|subnet| subnet.observed.prefixes).collect());
    let is_settled = own.as_ref().is_none_or(|own| own.status != "waiting");
    let rules = own.iter().chain(&others).flat_map(Native::rules);
    Ok(Observation::new(network, network, owner.map(Owner::Request), is_settled, Firewall::new(owner, covered, rules)))
}

async fn perimeter(account: &Team, network: &str, asked: Option<Uuid>) -> Result<Perimeter, ProviderError> {
    let (tag, listed) = (network_tag(network), account.client.list::<Droplet>(["droplets"], []));
    let (listed, droplets) = join(account.client.list::<Native>([PATH], []), listed).await;
    let droplets = droplets?.into_iter().filter(|droplet| droplet.vpc_uuid.as_deref() == Some(network)).collect_vec();
    let applies = |firewall: &Native| {
        let covers = |droplet: &Droplet| firewall.droplet_ids.contains(&droplet.id) || !firewall.tags.is_disjoint(&droplet.tags);
        firewall.tags.contains(&tag) || droplets.iter().any(covers)
    };
    let is_own = |firewall: &Native| asked.map_or_else(|| firewall.tags.contains(&tag) && firewall.owner().is_some(), |owner| firewall.owner() == Some(owner));
    let (own, others): (Vec<_>, Vec<_>) = listed?.into_iter().partition(is_own);
    let exposed = droplets.iter().filter(|droplet| !droplet.tags.contains(&tag)).map(|droplet| droplet.id.to_string()).collect();
    Ok(Perimeter { own: PROVIDER.unique(network, own)?, others: others.into_iter().filter(applies).collect(), exposed })
}

fn every(peers: &[IpNet]) -> BTreeSet<IngressRule> {
    iproduct!([Protocol::Tcp, Protocol::Udp, Protocol::Icmp], peers).map(|(protocol, source)| IngressRule { protocol, ports: Ports::ALL, source: *source }).collect()
}

fn rules(allowed: &BTreeSet<IngressRule>, peers: &str) -> Vec<Value> {
    let by_port = allowed.iter().map(|rule| ((rule.protocol, rule.ports), rule.source)).into_group_map();
    let rule = |((protocol, ports), sources): ((Protocol, Ports), Vec<IpNet>)| {
        let ports = if ports == Ports::ALL { "0".to_owned() } else { format!("{}-{}", ports.first, ports.last) };
        json!({ "protocol": protocol, "ports": ports, peers: { "addresses": sources } })
    };
    by_port.into_iter().sorted().map(rule).collect()
}
