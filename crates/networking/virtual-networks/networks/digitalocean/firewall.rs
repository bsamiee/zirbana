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
use zirbana_accounts::{Discovery, Guarantees, Idempotency, MutationBatch, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Supplier, http::omit_nulls};

use super::PROVIDER;
use crate::networks::{NAME, named};
use crate::resources::{Firewall, FirewallRequest, INTERNET, IngressRule, NativeRule, Network, Ports, Protocol, Verdict};

// --- [VALUES] --------------------------------------------------------------------------

const PATH: &str = "firewalls";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct FirewallResponse {
    id: String,
    name: String,
    status: String,
    pending_changes: Option<Vec<Value>>,
    droplet_ids: Option<BTreeSet<u64>>,
    tags: Option<BTreeSet<String>>,
    inbound_rules: Option<Vec<FirewallRule>>,
    outbound_rules: Option<Vec<Value>>,
}

impl FirewallResponse {
    fn owner(&self) -> Option<Uuid> { Owner::named(NAME, &self.name)?.request() }

    fn rules(&self) -> impl Iterator<Item = &FirewallRule> { self.inbound_rules.iter().flatten() }

    fn is_tagged(&self, tag: &str) -> bool { self.tags.as_ref().is_some_and(|tags| tags.contains(tag)) }

    fn guards(&self, droplet: &Droplet) -> bool { self.droplet_ids.as_ref().is_some_and(|ids| ids.contains(&droplet.id)) || droplet.tags.iter().any(|tag| self.is_tagged(tag)) }
}

#[derive(Serialize, Deserialize, derive_more::Display)]
#[display("{} {protocol} {} from {}", action.as_deref().unwrap_or("allow"), ports.as_deref().unwrap_or("0"), sources.iter().map(|(kind, named)| format!("{kind} {named}")).join(", "))]
struct FirewallRule {
    action: Option<String>,
    protocol: String,
    ports: Option<String>,
    #[serde(default)]
    sources: Map<String, Value>,
}

impl FirewallRule {
    fn verdict(&self) -> Verdict { if self.action.as_deref().is_none_or(|action| action == "allow") { Verdict::Allow } else { Verdict::Deny } }

    fn admitted(&self) -> Option<BTreeSet<IngressRule>> { self.traffic().filter(|_| self.verdict() == Verdict::Allow) }

    fn traffic(&self) -> Option<BTreeSet<IngressRule>> {
        self.sources.iter().all(|(kind, named)| kind == "addresses" || named.is_null() || named.as_array().is_some_and(Vec::is_empty)).then_some(())?;
        let sources = self.sources.get("addresses")?.as_array()?.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?;
        let ports = self.ports.as_deref().map(str::trim).filter(|ports| !matches!(*ports, "0" | ""));
        IngressRule::read(&self.protocol, ports, sources).filter(|rules| !rules.is_empty())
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
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Firewall> {
        let read = async move {
            let (networks, held) = join(Supplier::<Network>::list(self).try_collect::<Vec<_>>(), firewalls_and_droplets(self)).await;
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

    async fn find_order(&self, wanted: &FirewallRequest<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        let held = firewalls_and_droplets(self).await?;
        let own = owned(wanted.network, &held.0, owner)?;
        Ok(Some(observe(wanted.network, &held, own, &wanted.ingress)))
    }

    async fn apply(&self, _: &Observation<Firewall>, wanted: &FirewallRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (owner, tag, current) = (wanted.owner, network_tag(wanted.network), firewalls_and_droplets(self).await?);
        let own = owned(wanted.network, &current.0, owner)?;
        let held = observe(wanted.network, &current, own, &wanted.ingress).observed;
        let inbound = held.managed(wanted);
        let has_rules = own.is_some() && held.ingress == inbound;
        let guard = async {
            let exposed = inside(wanted.network, &current.1).filter(|droplet| !droplet.tags.contains(&tag)).map(|droplet| droplet.id.to_string()).collect_vec();
            self.client.tag(&tag, "droplet", exposed.iter().map(String::as_str)).await.map(|()| None)
        };
        if has_rules && own.is_some_and(|own| own.is_tagged(&tag)) {
            return guard.await;
        }
        let unread = own.into_iter().flat_map(FirewallResponse::rules).filter(|rule| rule.admitted().is_none()).map(|rule| json!(rule));
        let outbound = || json!(["tcp", "udp", "icmp"].map(|protocol| json!({ "protocol": protocol, "ports": "0", "destinations": { "addresses": INTERNET } })));
        let body = json!({
            "name": named(owner),
            "droplet_ids": own.and_then(|own| own.droplet_ids.as_ref()),
            "tags": own.and_then(|own| own.tags.as_ref()).into_iter().flatten().chain([&tag]).collect::<BTreeSet<_>>(),
            "inbound_rules": rules(&inbound).into_iter().chain(unread).collect_vec(),
            "outbound_rules": own.map_or_else(outbound, |own| json!(own.outbound_rules)),
        });
        let (method, path) = own.map_or((Method::POST, vec![PATH]), |own| (Method::PUT, vec![PATH, &own.id]));
        let attach = async { self.client.tag(&tag, "droplet", []).await.map(|()| None) };
        let apply = async { self.client.submit(method, path, Some(&omit_nulls(body))).await.map(|()| None) };
        MutationBatch::default().then([attach]).await?.then([apply]).await?.then(has_rules.then_some(guard)).await.map(|sent| sent.operation)
    }

    async fn delete(&self, found: &Observation<Firewall>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let network = found.identity.id.as_str();
        let (firewalls, droplets) = firewalls_and_droplets(self).await?;
        let Some(own) = owned(network, &firewalls, PROVIDER.owner(found)?)? else { return Ok(None) };
        let would_lose_firewall = |droplet: &&Droplet| firewalls.iter().filter(|firewall| firewall.guards(droplet)).map(|firewall| &firewall.id).eq([&own.id]);
        let unprotected = inside(network, &droplets).filter(would_lose_firewall).map(|droplet| droplet.id).collect_vec();
        unprotected.is_empty().ok_or_else(|| PROVIDER.refuse(format_args!("Droplets {}", unprotected.iter().format(", ")), Refusal::State("no other firewall stands in front of them")))?;
        self.client.delete([PATH, &own.id]).await.map(|()| None)
    }
}

// --- [OBSERVATIONS]

async fn firewalls_and_droplets(team: &Team) -> Result<(Vec<FirewallResponse>, Vec<Droplet>), ProviderError> {
    let listed = |kind| team.client.list::<Droplet>(["droplets"], [("type", kind)]);
    let (firewalls, plain, gpus) = join3(team.client.list([PATH], []), listed("droplets"), listed("gpus")).await;
    Ok((firewalls?, plain?.into_iter().chain(gpus?).collect()))
}

fn inside<'droplet>(network: &str, droplets: &'droplet [Droplet]) -> impl Iterator<Item = &'droplet Droplet> { droplets.iter().filter(move |droplet| droplet.vpc_uuid.as_deref() == Some(network)) }

fn owned<'native>(network: &str, firewalls: &'native [FirewallResponse], owner: Uuid) -> Result<Option<&'native FirewallResponse>, ProviderError> {
    PROVIDER.unique(format_args!("the firewall of {network}"), firewalls.iter().filter(|firewall| firewall.owner() == Some(owner)))
}

fn observe(network: &str, (firewalls, droplets): &(Vec<FirewallResponse>, Vec<Droplet>), own: Option<&FirewallResponse>, wanted: &BTreeSet<IngressRule>) -> Observation<Firewall> {
    let (tag, owner) = (network_tag(network), own.and_then(FirewallResponse::owner));
    let droplets = inside(network, droplets).collect_vec();
    let is_own = |firewall: &FirewallResponse| own.is_some_and(|own| own.id == firewall.id);
    let stands = |firewall: &&FirewallResponse| is_own(firewall) || firewall.is_tagged(&tag) || droplets.iter().any(|droplet| firewall.guards(droplet));
    let rules = firewalls.iter().filter(stands).flat_map(|firewall| firewall.rules().map(move |rule| (firewall, rule)));
    let others = rules.filter(|(firewall, rule)| !is_own(firewall) || rule.admitted().is_none()).map(|(firewall, rule)| NativeRule {
        verdict: rule.verdict(),
        traffic: rule.traffic().filter(|_| is_own(firewall) || firewall.is_tagged(&tag)),
        text: format!("{}: {rule}", firewall.name),
        ..
    });
    let ours = own.map(|own| {
        let admitted = own.rules().filter_map(FirewallRule::admitted).flatten().collect();
        NativeRule { mark: owner, traffic: Some(combine_protocol_rules(&admitted, wanted)), text: own.name.clone(), .. }
    });
    let is_covered = own.is_some_and(|own| own.is_tagged(&tag)) && droplets.iter().all(|droplet| droplet.tags.contains(&tag));
    let held = Firewall::read(owner, others.chain(ours), wanted, |_| Some(0));
    let firewall = Firewall { exposes_machines: !is_covered, unmanaged: combine_protocol_rules(&held.unmanaged, &BTreeSet::new()), ..held };
    let failure = own.filter(|own| own.status == "failed").map(|own| format!("{} {}", own.status, own.pending_changes.iter().flatten().format(", ")));
    let failure = failure.or_else(|| firewall.obstacle(wanted));
    let is_applied = own.is_none_or(|own| own.status != "waiting");
    Observation { failure, ..Observation::new(network, network, owner.map(Owner::Request), is_applied, firewall) }
}

// --- [RULES]

fn protocol_rules(rule: &IngressRule) -> impl Iterator<Item = ((&'static str, Ports), IpNet)> + use<> {
    let protocols = match rule.protocol {
        Protocol::Tcp(ports) => [Some(("tcp", ports)), None, None],
        Protocol::Udp(ports) => [Some(("udp", ports)), None, None],
        Protocol::Icmp => [Some(("icmp", Ports::ALL)), None, None],
        Protocol::Any => ["tcp", "udp", "icmp"].map(|name| Some((name, Ports::ALL))),
    };
    let source = rule.source;
    protocols.into_iter().flatten().map(move |protocol| (protocol, source))
}

fn rules(allowed: &BTreeSet<IngressRule>) -> Vec<Value> {
    let grouped = allowed.iter().flat_map(protocol_rules).collect::<BTreeSet<_>>().into_iter().chunk_by(|(kind, _)| *kind);
    let described = grouped.into_iter().map(|((protocol, ports), held)| {
        let ports = if ports == Ports::ALL { "0".to_owned() } else { ports.to_string() };
        json!({ "protocol": protocol, "ports": ports, "sources": { "addresses": held.map(|(_, source)| source).collect_vec() } })
    });
    described.collect()
}

fn combine_protocol_rules(held: &BTreeSet<IngressRule>, wanted: &BTreeSet<IngressRule>) -> BTreeSet<IngressRule> {
    let joined = held.iter().map(|rule| IngressRule { protocol: Protocol::Any, ..*rule }).collect::<BTreeSet<_>>();
    let parts = held.iter().flat_map(protocol_rules).collect::<BTreeSet<_>>();
    let (_, whole) = [wanted, &joined, held].into_iter().fold((parts, BTreeSet::new()), |(left, told), candidates| {
        let whole = candidates.iter().filter(|rule| protocol_rules(rule).all(|entry| left.contains(&entry))).copied().collect::<BTreeSet<_>>();
        (&left - &whole.iter().flat_map(protocol_rules).collect::<BTreeSet<_>>(), &told | &whole)
    });
    whole
}
