use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::join;
use futures::{StreamExt, TryStreamExt, stream};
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
use crate::resources::{Firewall, INTERNET, IngressRule, Network, Perimeter, Ports, Protocol};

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

    fn guards(&self, droplet: &Droplet) -> bool {
        self.droplet_ids.as_ref().is_some_and(|ids| ids.contains(&droplet.id)) || droplet.tags.iter().flatten().any(|tag| is_tagged(self.tags.as_ref(), tag))
    }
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

    fn admitted(&self) -> Option<Vec<IngressRule>> {
        let is_ranged = self.sources.iter().all(|(kind, named)| kind == "addresses" || named.as_array().is_none_or(Vec::is_empty));
        let sources = self.sources.get("addresses").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
        IngressRule::read(&self.protocol, self.ports.as_deref(), sources).filter(|_| is_ranged && !self.denies())
    }
}

#[derive(Deserialize)]
struct Droplet {
    id: u64,
    vpc_uuid: Option<String>,
    tags: Option<BTreeSet<String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Firewall> for Team {
    fn list(&self) -> Discovery<'_, Firewall> {
        let read = async move {
            let (networks, held) = join(Supplier::<Network>::list(self).try_collect::<Vec<_>>(), natives(self)).await;
            let (networks, (firewalls, droplets)) = (networks?, held?);
            let found = networks.into_iter().map(|network| {
                let found = observe(&network.identity.id, &firewalls, &droplets, None);
                found.map(|found| Observation { location: network.location, ..found })
            });
            Ok::<_, ProviderError>(stream::iter(found.collect_vec()))
        };
        stream::once(read).try_flatten().boxed()
    }

    async fn recover(&self, wanted: &Perimeter<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        let (firewalls, droplets) = natives(self).await?;
        observe(wanted.network, &firewalls, &droplets, Some((owner, &wanted.ingress))).map(Some)
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, wanted: Perimeter<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let tag = network_tag(wanted.network);
        let everything = INTERNET.map(|source| IngressRule { protocol: Protocol::Any, source }).into();
        let body = json!({ "name": named(owner), "tags": [&tag], "inbound_rules": rules(&wanted.ingress, "sources"), "outbound_rules": rules(&everything, "destinations") });
        self.client.tag(&tag, "droplet", []).await?;
        self.client.submit(Method::POST, [PATH], Some(&body)).await.map(|()| Submission::new(wanted.network, None))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Firewall>, wanted: &Perimeter<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (tag, held) = (network_tag(wanted.network), &found.observed);
        let (opened, closed) = (held.opens(wanted), held.closes(wanted));
        let firewalls = self.client.list::<Native>([PATH], []).await?;
        match owned(wanted.network, &firewalls, found.owning_request())? {
            Some(own) if is_tagged(own.tags.as_ref(), &tag) && opened.is_empty() && closed.is_empty() => {
                let droplets = droplets(self).await?;
                let exposed = inside(wanted.network, &droplets).filter(|droplet| !is_tagged(droplet.tags.as_ref(), &tag)).map(|droplet| droplet.id.to_string()).collect_vec();
                self.client.tag(&tag, "droplet", exposed.iter().map(String::as_str)).await
            }
            Some(own) => {
                let admitted = &(&held.ingress - &closed) | &wanted.ingress;
                let unread = own.rules().filter(|rule| rule.admitted().is_none()).map(|rule| json!(rule));
                let body = json!({
                    "name": own.name,
                    "droplet_ids": own.droplet_ids,
                    "tags": own.tags.iter().flatten().chain([&tag]).collect::<BTreeSet<_>>(),
                    "inbound_rules": rules(&admitted, "sources").into_iter().chain(unread).collect_vec(),
                    "outbound_rules": own.outbound_rules,
                });
                self.client.submit(Method::PUT, [PATH, &own.id], Some(&stated(body))).await
            }
            None => Ok(()),
        }
        .map(|()| None)
    }

    async fn delete(&self, found: &Observation<Firewall>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let network = found.identity.id.as_str();
        let (firewalls, droplets) = natives(self).await?;
        let Some(own) = owned(network, &firewalls, found.owning_request())? else { return Ok(None) };
        let guarded = inside(network, &droplets).filter(|droplet| own.guards(droplet));
        let bared = guarded.filter(|droplet| firewalls.iter().all(|firewall| firewall.id == own.id || !firewall.guards(droplet))).map(|droplet| droplet.id).collect_vec();
        bared.is_empty().ok_or_else(|| PROVIDER.refuse(format_args!("Droplets {}", bared.iter().format(", ")), Refusal::State("no other firewall stands in front of them")))?;
        self.client.delete([PATH, &own.id]).await.map(|()| None)
    }
}

// --- [OBSERVATIONS]

async fn natives(team: &Team) -> Result<(Vec<Native>, Vec<Droplet>), ProviderError> {
    let (firewalls, droplets) = join(team.client.list([PATH], []), droplets(team)).await;
    Ok((firewalls?, droplets?))
}

async fn droplets(team: &Team) -> Result<Vec<Droplet>, ProviderError> {
    let listed = |kind| team.client.list::<Droplet>(["droplets"], [("type", kind)]);
    let (plain, gpus) = join(listed("droplets"), listed("gpus")).await;
    Ok(plain?.into_iter().chain(gpus?).collect())
}

fn inside<'droplet>(network: &str, droplets: &'droplet [Droplet]) -> impl Iterator<Item = &'droplet Droplet> { droplets.iter().filter(move |droplet| droplet.vpc_uuid.as_deref() == Some(network)) }

fn is_tagged(tags: Option<&BTreeSet<String>>, tag: &str) -> bool { tags.is_some_and(|tags| tags.contains(tag)) }

fn owned<'native>(network: &str, firewalls: &'native [Native], owner: Option<Uuid>) -> Result<Option<&'native Native>, ProviderError> {
    PROVIDER.unique(format_args!("the firewall of {network}"), firewalls.iter().filter(|firewall| owner.is_some() && firewall.owner() == owner))
}

fn observe(network: &str, firewalls: &[Native], droplets: &[Droplet], asked: Option<(Uuid, &BTreeSet<IngressRule>)>) -> Result<Observation<Firewall>, ProviderError> {
    let tag = network_tag(network);
    let droplets = inside(network, droplets).collect_vec();
    let reaches_all = |firewall: &Native| is_tagged(firewall.tags.as_ref(), &tag);
    let own = match asked {
        Some((owner, _)) => owned(network, firewalls, Some(owner))?,
        None => firewalls.iter().find(|firewall| reaches_all(firewall) && firewall.owner().is_some()),
    };
    let others = firewalls.iter().filter(|firewall| own.is_none_or(|own| own.id != firewall.id));
    let others = others.filter(|firewall| reaches_all(firewall) || droplets.iter().any(|droplet| firewall.guards(droplet))).collect_vec();
    let is_cut = others.iter().copied().chain(own).flat_map(Native::rules).any(Rule::denies);
    let (kept, unread): (Vec<_>, Vec<_>) = own.into_iter().flat_map(Native::rules).map(|rule| rule.admitted().ok_or_else(|| rule.to_string())).partition_result();
    let foreign = others.iter().flat_map(|firewall| firewall.rules().map(move |rule| (*firewall, rule)));
    let foreign = foreign.map(|(firewall, rule)| rule.admitted().filter(|_| !is_cut && reaches_all(firewall)).ok_or_else(|| format!("{}: {rule}", firewall.name)));
    let (open, partial): (Vec<_>, Vec<_>) = foreign.partition_result();
    let is_covered = own.is_some_and(reaches_all) && droplets.iter().all(|droplet| is_tagged(droplet.tags.as_ref(), &tag));
    let firewall = Firewall {
        subnets: (!is_covered).then(BTreeSet::new),
        ingress: gathered(kept, asked.map(|(_, wanted)| wanted)),
        unmanaged: gathered(open, None),
        undecoded: unread.into_iter().chain(partial).collect(),
    };
    let failure = own.filter(|own| own.status == "failed").map(|own| format!("{} {}", own.status, own.pending_changes.iter().flatten().format(", ")));
    let is_applied = own.is_none_or(|own| own.status != "waiting");
    Ok(Observation { failure, ..Observation::new(network, network, own.and_then(Native::owner).map(Owner::Request), is_applied, firewall) })
}

// --- [RULES]

fn native(protocol: Protocol) -> Vec<(&'static str, Ports)> {
    match protocol {
        Protocol::Tcp(ports) => vec![("tcp", ports)],
        Protocol::Udp(ports) => vec![("udp", ports)],
        Protocol::Icmp => vec![("icmp", Ports::ALL)],
        Protocol::Any => ["tcp", "udp", "icmp"].map(|name| (name, Ports::ALL)).into(),
    }
}

fn rules(allowed: &BTreeSet<IngressRule>, peers: &str) -> Vec<Value> {
    let natives = allowed.iter().flat_map(|rule| native(rule.protocol).into_iter().map(|kind| (kind, rule.source))).collect::<BTreeSet<_>>();
    let grouped = natives.into_iter().chunk_by(|(kind, _)| *kind);
    let described = grouped.into_iter().map(|((protocol, ports), held)| {
        let ports = if ports == Ports::ALL { "0".to_owned() } else { ports.to_string() };
        json!({ "protocol": protocol, "ports": ports, peers: { "addresses": held.map(|(_, source)| source).collect_vec() } })
    });
    described.collect()
}

fn gathered(read: Vec<Vec<IngressRule>>, wanted: Option<&BTreeSet<IngressRule>>) -> BTreeSet<IngressRule> {
    let held = read.into_iter().flatten().collect();
    let (stated, rest) = whole(&held, wanted.into_iter().flatten().copied());
    let (joined, rest) = whole(&rest, rest.iter().map(|rule| IngressRule { protocol: Protocol::Any, ..*rule }));
    [stated, joined, rest].into_iter().flatten().collect()
}

fn whole(held: &BTreeSet<IngressRule>, candidates: impl Iterator<Item = IngressRule>) -> (BTreeSet<IngressRule>, BTreeSet<IngressRule>) {
    let parts = |rule: IngressRule| {
        let protocols = native(rule.protocol).into_iter().filter_map(|(name, ports)| Protocol::read(name, ports)).flatten();
        protocols.map(move |protocol| IngressRule { protocol, ..rule })
    };
    let found = candidates.filter(|rule| parts(*rule).all(|part| held.contains(&part))).collect::<BTreeSet<_>>();
    let rest = held - &found.iter().copied().flat_map(parts).collect::<BTreeSet<_>>();
    (found, rest)
}
