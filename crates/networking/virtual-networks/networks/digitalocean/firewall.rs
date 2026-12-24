use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::collections::BTreeSet;

use futures::future::{join, join_all};
use ipnet::IpNet;
use itertools::{Itertools, iproduct};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Team, network_tag};
use zirbana_accounts::{Lookup, Observation, Operation, Owner, Progress, ProviderError, Refusal, Submission};

use super::{DROPLET, NAME, PROVIDER, named_owner};
use crate::resources::{Firewall, IngressRule, Ports, Protocol, Resource};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const PATH: &str = "firewalls";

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
pub(super) struct Native {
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
    fn inbound(&self) -> BTreeSet<IngressRule> { self.inbound_rules.iter().filter_map(|rule| rule.read().ok()).flatten().collect() }

    fn rules(&self, is_own: bool) -> impl Iterator<Item = (bool, Result<IngressRule, String>)> {
        let private = every(&PRIVATE);
        let decoded = self.inbound_rules.iter().flat_map(|rule| rule.read().map_or_else(|text| vec![Err(text)], |rules| rules.into_iter().map(Ok).collect()));
        decoded.filter(move |rule| !is_own || rule.as_ref().map_or(true, |rule| !private.contains(rule))).map(move |rule| (is_own, rule))
    }

    fn sends_everywhere(&self) -> bool {
        let sent = self.outbound_rules.iter().map(Rule::read).flatten_ok().collect::<Result<BTreeSet<_>, _>>();
        sent.is_ok_and(|sent| sent == every(&EVERYWHERE))
    }

    pub(super) fn observe(&self) -> Observation<Resource> {
        let owner = named_owner(&self.name);
        let network = self.tags.iter().find_map(|tag| tag.strip_prefix(&network_tag(""))).map(str::to_owned);
        let found = Observation::new(&self.id, &self.id, owner.clone(), self.status == "succeeded", Firewall::new(network, self.rules(owner.is_some())).into());
        Observation { name: Some(self.name.clone()), ..found }
    }
}

#[derive(Deserialize)]
struct Single {
    firewall: Native,
}

#[derive(Deserialize)]
struct Droplet {
    id: u64,
    tags: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn list(account: &Team) -> Result<Vec<Native>, ProviderError> { account.client.list([PATH], []).await }

async fn perimeter(account: &Team, network: &str, owner: Uuid) -> Result<(Option<Native>, Vec<Native>, Vec<String>), ProviderError> {
    let (listed, droplets) = join(list(account), droplets(account, network)).await;
    let (listed, droplets) = (listed?, droplets?);
    let (name, tag) = (Lookup::Owner(owner).name(NAME), network_tag(network));
    let (own, others): (Vec<_>, Vec<_>) = listed.into_iter().partition(|firewall| firewall.name == name);
    let applies = |firewall: &Native| {
        let covers = |droplet: &Droplet| firewall.droplet_ids.contains(&droplet.id) || !firewall.tags.is_disjoint(&droplet.tags);
        firewall.tags.contains(&tag) || droplets.iter().any(covers)
    };
    let exposed = droplets.iter().filter(|droplet| !droplet.tags.contains(&tag)).map(|droplet| droplet.id.to_string()).collect();
    Ok((PROVIDER.unique(&*name, own)?, others.into_iter().filter(applies).collect(), exposed))
}

pub(super) async fn read(account: &Team, network: &str, owner: Uuid) -> Result<Observation<Resource>, ProviderError> {
    let (own, others, exposed) = perimeter(account, network, owner).await?;
    let is_applied = own.as_ref().is_some_and(|firewall| firewall.status == "succeeded" && firewall.sends_everywhere() && firewall.inbound().is_superset(&every(&PRIVATE)));
    let rules = own.iter().flat_map(|firewall| firewall.rules(true)).chain(others.iter().flat_map(|firewall| firewall.rules(false)));
    let firewall = Firewall::new(Some(network.to_owned()), rules);
    let name = Lookup::Owner(owner).name(NAME);
    let id = own.as_ref().map_or(&*name, |held| held.id.as_str());
    let immutable = own.as_ref().map_or_else(|| id.to_owned(), |held| format!("{PATH}/{}", held.id));
    Ok(Observation::new(id, immutable, Some(Owner::Request(owner)), is_applied && exposed.is_empty(), firewall.into()))
}

pub(super) async fn put(account: &Team, network: &str, owner: Uuid) -> Result<Submission, ProviderError> {
    let (own, _, exposed) = perimeter(account, network, owner).await?;
    let tag = network_tag(network);
    account.client.tag(&tag, "droplet", exposed.iter().map(String::as_str)).await?;
    let private = every(&PRIVATE);
    let held = own.as_ref().map_or_default(Native::inbound);
    let is_held = own.as_ref().is_some_and(|firewall| firewall.status != "failed" && firewall.sends_everywhere() && held.is_superset(&private) && firewall.tags.contains(&tag));
    let body = json!({
        "name": Lookup::Owner(owner).name(NAME), "tags": [tag],
        "inbound_rules": rules(&(&held | &private), "sources"), "outbound_rules": rules(&every(&EVERYWHERE), "destinations")
    });
    let firewall = match own {
        Some(firewall) if is_held => firewall,
        Some(firewall) => account.client.write::<Single>(Method::PUT, [PATH, &firewall.id], &body).await?.firewall,
        None => account.client.write::<Single>(Method::POST, [PATH], &body).await?.firewall,
    };
    Ok(Submission::new(&firewall.id, Operation::new(PROVIDER, firewall.id.clone().into())))
}

pub(super) async fn change_rule(account: &Team, method: Method, firewall: &str, rule: IngressRule) -> Result<Submission, ProviderError> {
    (rule.protocol != Protocol::Any).ok_or_else(|| PROVIDER.refuse(rule, Refusal::Unsupported("a firewall rule names one protocol")))?;
    let body = json!({ "inbound_rules": rules(&BTreeSet::from([rule]), "sources") });
    account.client.submit(method, [PATH, firewall, "rules"], Some(&body)).await?;
    Ok(Submission::new(firewall, Operation::new(PROVIDER, firewall.into())))
}

pub(super) async fn progress(account: &Team, operation: &Operation) -> Result<Progress, ProviderError> {
    let id = operation.receipt::<String>(PROVIDER)?;
    Ok(match account.client.find::<Single>([PATH, &id]).await?.map(|found| found.firewall.status).as_deref() {
        None => Progress::Expired,
        Some("succeeded") => Progress::Finished,
        Some("waiting") => Progress::Pending { after: None },
        Some(status) => Progress::Failed { reason: format!("firewall {id} is {status} on its Droplets") },
    })
}

async fn droplets(account: &Team, network: &str) -> Result<Vec<Droplet>, ProviderError> {
    #[derive(Deserialize)]
    struct Member {
        urn: String,
    }
    #[derive(Deserialize)]
    struct Answer {
        droplet: Droplet,
    }

    let members = account.client.list::<Member>(["vpcs", network, "members"], [("resource_type", "droplet")]).await?;
    let found = join_all(members.iter().filter_map(|member| member.urn.strip_prefix(DROPLET)).map(async |id| account.client.find::<Answer>(["droplets", id]).await)).await;
    found.into_iter().filter_map(Result::transpose).map_ok(|answer| answer.droplet).collect()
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
