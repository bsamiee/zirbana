use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::{join, join3};
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Team, network_tag};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Discovery, Observation, Operation, Owner, ProviderError, Refusal, Replay, Submission, Supplier};

use super::PROVIDER;
use crate::networks::{named, named_owner};
use crate::resources::{Firewall, INTERNET, IngressRule, NativeRule, Network, Perimeter, Ports, Protocol};

// --- [VALUES] --------------------------------------------------------------------------

const PATH: &str = "firewalls";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    status: String,
    pending_changes: Option<Vec<Value>>,
    droplet_ids: Option<BTreeSet<u64>>,
    tags: Option<BTreeSet<String>>,
    inbound_rules: Option<Vec<Rule>>,
    outbound_rules: Option<Vec<Value>>,
}

impl Native {
    fn owner(&self) -> Option<Uuid> { named_owner(&self.name)?.request() }

    fn rules(&self) -> impl Iterator<Item = &Rule> { self.inbound_rules.iter().flatten() }

    fn is_tagged(&self, tag: &str) -> bool { self.tags.as_ref().is_some_and(|tags| tags.contains(tag)) }

    fn guards(&self, droplet: &Droplet) -> bool { self.droplet_ids.as_ref().is_some_and(|ids| ids.contains(&droplet.id)) || droplet.tags.iter().any(|tag| self.is_tagged(tag)) }
}

#[derive(Serialize, Deserialize, derive_more::Display)]
#[display("{} {protocol} {} from {}", action.as_deref().unwrap_or("allow"), ports.as_deref().unwrap_or("0"), sources.iter().map(|(kind, named)| format!("{kind} {named}")).join(", "))]
struct Rule {
    action: Option<String>,
    protocol: String,
    ports: Option<String>,
    #[serde(default)]
    sources: Map<String, Value>,
}

impl Rule {
    fn denies(&self) -> bool { self.action.as_deref().is_some_and(|action| action != "allow") }

    fn admitted(&self) -> Option<BTreeSet<IngressRule>> { self.traffic().filter(|_| !self.denies()) }

    fn traffic(&self) -> Option<BTreeSet<IngressRule>> {
        let is_ranged = self.sources.iter().all(|(kind, named)| kind == "addresses" || named.as_array().is_none_or(Vec::is_empty));
        let sources = self.sources.get("addresses").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
        IngressRule::read(&self.protocol, self.ports.as_deref(), sources).filter(|_| is_ranged)
    }
}

#[derive(Deserialize)]
struct Droplet {
    id: u64,
    vpc_uuid: Option<String>,
    #[serde(default)]
    tags: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Firewall> for Team {
    fn list(&self) -> Discovery<'_, Firewall> {
        let read = async move {
            let (networks, held) = join(Supplier::<Network>::list(self).try_collect::<Vec<_>>(), natives(self)).await;
            let held = held?;
            let found = networks?.into_iter().map(move |network| {
                let tag = network_tag(&network.identity.id);
                let own = held.0.iter().find(|firewall| firewall.is_tagged(&tag) && firewall.owner().is_some());
                Ok(Observation { location: network.location, ..observe(&network.identity.id, &held, own, &BTreeSet::new()) })
            });
            Ok::<_, ProviderError>(stream::iter(found))
        };
        stream::once(read).try_flatten().boxed()
    }

    async fn recover(&self, wanted: &Perimeter<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        let held = natives(self).await?;
        let own = owned(wanted.network, &held.0, Some(owner))?;
        Ok(Some(observe(wanted.network, &held, own, &wanted.ingress)))
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, wanted: Perimeter<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let tag = network_tag(wanted.network);
        let outbound = ["tcp", "udp", "icmp"].map(|protocol| json!({ "protocol": protocol, "ports": "0", "destinations": { "addresses": INTERNET } }));
        let body = json!({ "name": named(owner), "tags": [&tag], "inbound_rules": rules(&wanted.ingress), "outbound_rules": outbound });
        self.client.tag(&tag, "droplet", []).await?;
        self.client.submit(Method::POST, [PATH], Some(&body)).await.map(|()| Submission::new(wanted.network, None))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Firewall>, wanted: &Perimeter<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (firewalls, droplets) = natives(self).await?;
        let Some(own) = owned(wanted.network, &firewalls, found.owning_request())? else { return Ok(None) };
        let (tag, held) = (network_tag(wanted.network), own.rules().filter_map(Rule::admitted).flatten().collect::<BTreeSet<_>>());
        let inbound = rules(&if wanted.closes { wanted.ingress.clone() } else { &held | &wanted.ingress });
        let written = if own.is_tagged(&tag) && rules(&held) == inbound {
            let exposed = inside(wanted.network, &droplets).filter(|droplet| !droplet.tags.contains(&tag)).map(|droplet| droplet.id.to_string()).collect_vec();
            self.client.tag(&tag, "droplet", exposed.iter().map(String::as_str)).await
        } else {
            let unread = own.rules().filter(|rule| rule.admitted().is_none()).map(|rule| json!(rule));
            let body = json!({
                "name": own.name,
                "droplet_ids": own.droplet_ids,
                "tags": own.tags.iter().flatten().chain([&tag]).collect::<BTreeSet<_>>(),
                "inbound_rules": inbound.into_iter().chain(unread).collect_vec(),
                "outbound_rules": own.outbound_rules,
            });
            self.client.tag(&tag, "droplet", []).await?;
            self.client.submit(Method::PUT, [PATH, &own.id], Some(&stated(body))).await
        };
        written.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Firewall>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let network = found.identity.id.as_str();
        let (firewalls, droplets) = natives(self).await?;
        let Some(own) = owned(network, &firewalls, found.owning_request())? else { return Ok(None) };
        let is_bared = |droplet: &&Droplet| firewalls.iter().filter(|firewall| firewall.guards(droplet)).map(|firewall| &firewall.id).eq([&own.id]);
        let bared = inside(network, &droplets).filter(is_bared).map(|droplet| droplet.id).collect_vec();
        bared.is_empty().ok_or_else(|| PROVIDER.refuse(format_args!("Droplets {}", bared.iter().format(", ")), Refusal::State("no other firewall stands in front of them")))?;
        self.client.delete([PATH, &own.id]).await.map(|()| None)
    }
}

// --- [OBSERVATIONS]

async fn natives(team: &Team) -> Result<(Vec<Native>, Vec<Droplet>), ProviderError> {
    let listed = |kind| team.client.list::<Droplet>(["droplets"], [("type", kind)]);
    let (firewalls, plain, gpus) = join3(team.client.list([PATH], []), listed("droplets"), listed("gpus")).await;
    Ok((firewalls?, plain?.into_iter().chain(gpus?).collect()))
}

fn inside<'droplet>(network: &str, droplets: &'droplet [Droplet]) -> impl Iterator<Item = &'droplet Droplet> { droplets.iter().filter(move |droplet| droplet.vpc_uuid.as_deref() == Some(network)) }

fn owned<'native>(network: &str, firewalls: &'native [Native], owner: Option<Uuid>) -> Result<Option<&'native Native>, ProviderError> {
    PROVIDER.unique(format_args!("the firewall of {network}"), firewalls.iter().filter(|firewall| owner.is_some() && firewall.owner() == owner))
}

fn observe(network: &str, (firewalls, droplets): &(Vec<Native>, Vec<Droplet>), own: Option<&Native>, wanted: &BTreeSet<IngressRule>) -> Observation<Firewall> {
    let (tag, owner) = (network_tag(network), own.and_then(Native::owner));
    let droplets = inside(network, droplets).collect_vec();
    let is_own = |firewall: &Native| own.is_some_and(|own| own.id == firewall.id);
    let stands = |firewall: &&Native| is_own(firewall) || firewall.is_tagged(&tag) || droplets.iter().any(|droplet| firewall.guards(droplet));
    let rules = firewalls.iter().filter(stands).flat_map(|firewall| firewall.rules().map(move |rule| (firewall, rule)));
    let others = rules.filter(|(firewall, rule)| !is_own(firewall) || rule.admitted().is_none()).map(|(firewall, rule)| NativeRule {
        denies: rule.denies(),
        traffic: rule.traffic().filter(|_| is_own(firewall) || firewall.is_tagged(&tag)),
        text: format!("{}: {rule}", firewall.name),
        ..
    });
    let ours = own.map(|own| {
        let admitted = own.rules().filter_map(Rule::admitted).flatten().collect();
        NativeRule { mark: owner, traffic: Some(gathered(&admitted, wanted)), text: own.name.clone(), .. }
    });
    let is_covered = own.is_some_and(|own| own.is_tagged(&tag)) && droplets.iter().all(|droplet| droplet.tags.contains(&tag));
    let held = Firewall::new(owner, (!is_covered).then(BTreeSet::new), others.chain(ours), wanted.iter().map(|rule| (*rule, 0)));
    let firewall = Firewall { unmanaged: gathered(&held.unmanaged, &BTreeSet::new()), ..held };
    let failure = own.filter(|own| own.status == "failed").map(|own| format!("{} {}", own.status, own.pending_changes.iter().flatten().format(", ")));
    let failure = failure.or_else(|| firewall.obstacle(wanted));
    let is_applied = own.is_none_or(|own| own.status != "waiting");
    Observation { failure, ..Observation::new(network, network, owner.map(Owner::Request), is_applied, firewall) }
}

// --- [RULES]

fn native(rule: &IngressRule) -> BTreeSet<((&'static str, Ports), IpNet)> {
    let kinds = match rule.protocol {
        Protocol::Tcp(ports) => vec![("tcp", ports)],
        Protocol::Udp(ports) => vec![("udp", ports)],
        Protocol::Icmp => vec![("icmp", Ports::ALL)],
        Protocol::Any => ["tcp", "udp", "icmp"].map(|name| (name, Ports::ALL)).into(),
    };
    kinds.into_iter().map(|kind| (kind, rule.source)).collect()
}

fn rules(allowed: &BTreeSet<IngressRule>) -> Vec<Value> {
    let grouped = allowed.iter().flat_map(native).collect::<BTreeSet<_>>().into_iter().chunk_by(|(kind, _)| *kind);
    let described = grouped.into_iter().map(|((protocol, ports), held)| {
        let ports = if ports == Ports::ALL { "0".to_owned() } else { ports.to_string() };
        json!({ "protocol": protocol, "ports": ports, "sources": { "addresses": held.map(|(_, source)| source).collect_vec() } })
    });
    described.collect()
}

fn gathered(held: &BTreeSet<IngressRule>, wanted: &BTreeSet<IngressRule>) -> BTreeSet<IngressRule> {
    let joined = held.iter().map(|rule| IngressRule { protocol: Protocol::Any, ..*rule }).collect::<BTreeSet<_>>();
    let parts = held.iter().flat_map(native).collect::<BTreeSet<_>>();
    let (_, whole) = [wanted, &joined, held].into_iter().fold((parts, BTreeSet::new()), |(left, told), candidates| {
        let whole = candidates.iter().filter(|rule| native(rule).is_subset(&left)).copied().collect::<BTreeSet<_>>();
        (&left - &whole.iter().flat_map(native).collect::<BTreeSet<_>>(), &told | &whole)
    });
    whole
}
