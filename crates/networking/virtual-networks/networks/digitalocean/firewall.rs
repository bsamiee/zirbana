use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::join;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{DROPLETS, PROVIDER, Team, network_tag};
use zirbana_accounts::{Condition, Discovery, Guarantees, Idempotency, Mutations, Natives, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Supplier};
use zirbana_reachability::rules::{INTERNET, IngressRule, Ports, Protocol};

use crate::networks::{NAME, named};
use crate::resources::{Firewall, FirewallRequest, NativeRule, Network, Verdict};

// --- [VALUES] --------------------------------------------------------------------------

const PATH: &str = "firewalls";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Waiting,
    Failed,
    #[serde(other)]
    Succeeded,
}

#[derive(Deserialize)]
struct FirewallResponse {
    id: String,
    name: String,
    status: Status,
    pending_changes: Option<Vec<Value>>,
    droplet_ids: Option<BTreeSet<u64>>,
    tags: Option<BTreeSet<String>>,
    inbound_rules: Option<Vec<FirewallRule>>,
    outbound_rules: Option<Vec<Value>>,
}

impl FirewallResponse {
    fn owner(&self) -> Option<Uuid> { Owner::named(NAME, &self.name)?.request() }
    fn network(&self) -> Option<&str> { self.tags.iter().flatten().find_map(|tag| tag.strip_prefix(&network_tag(""))) }
    fn rules(&self) -> impl Iterator<Item = &FirewallRule> { self.inbound_rules.iter().flatten() }

    fn condition(&self) -> Condition {
        match self.status {
            Status::Waiting => Condition::Pending,
            Status::Failed => Condition::Failed(format!("it took no change of {}", self.pending_changes.iter().flatten().format(", "))),
            Status::Succeeded => Condition::Ready,
        }
    }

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

#[derive(Clone, Deserialize)]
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
            let networks = Supplier::<Network>::list(self).map_ok(|network| (network.identity.id, network.location));
            let (networks, held) = join(networks.try_collect::<BTreeMap<_, _>>(), firewalls_and_droplets(self)).await;
            let (networks, held) = (networks?, held?);
            let owned = held.0.iter().filter(|firewall| firewall.owner().is_some()).filter_map(|firewall| Some((firewall.network()?.to_owned(), firewall))).collect::<BTreeMap<_, _>>();
            let firewalls = networks.keys().chain(owned.keys()).unique().map(|network| {
                let location = networks.get(network).cloned().unwrap_or_default();
                Ok(Observation { location, ..observe(network, &held, owned.get(network).copied(), &BTreeSet::new()) })
            });
            Ok::<_, ProviderError>(stream::iter(firewalls.collect_vec()))
        };
        stream::once(read).try_flatten().boxed()
    }

    fn check(&self, wanted: &FirewallRequest<'_>) -> Result<(), ProviderError> {
        let unstated = wanted.ingress.iter().find(|rule| rule.protocol.wire().1 == Some(Ports::from(0)));
        unstated.map_or(Ok(()), |rule| Err(PROVIDER.refuse(rule, Refusal::Unsupported("DigitalOcean uses port zero to select all ports"))))
    }

    async fn find_order(&self, wanted: &FirewallRequest<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        let held = firewalls_and_droplets(self).await?;
        let own = owned(wanted.network, &held.0, owner)?;
        Ok(Some(observe(wanted.network, &held, own, &wanted.ingress)))
    }

    async fn apply(&self, _: &Observation<Firewall>, wanted: &FirewallRequest<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let (owner, tag, current) = (wanted.owner, network_tag(wanted.network), firewalls_and_droplets(self).await?);
        let own = owned(wanted.network, &current.0, owner)?;
        let held = observe(wanted.network, &current, own, &wanted.ingress).observed;
        let inbound = held.managed(wanted);
        let has_rules = own.is_some() && held.matches(wanted);
        let exposed = inside(wanted.network, &current.1).filter(|droplet| !droplet.tags.contains(&tag)).map(|droplet| droplet.id.to_string()).collect_vec();
        let guard = self.tag_resources(&tag, "droplet", exposed.iter().map(String::as_str));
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
        Mutations::new().then([self.tag_resources(&tag, "droplet", [])]).then([self.client.submit(method, path, Some(&body))]).then(has_rules.then_some(guard)).await
    }

    async fn delete(&self, found: &Observation<Firewall>, _: Uuid) -> Result<Operation, ProviderError> {
        let network = found.identity.id.as_str();
        let (firewalls, droplets) = firewalls_and_droplets(self).await?;
        let Some(own) = owned(network, &firewalls, PROVIDER.owner(found)?)? else { return Ok(Operation::default()) };
        let would_lose_firewall = |droplet: &&Droplet| firewalls.iter().filter(|firewall| firewall.guards(droplet)).map(|firewall| &firewall.id).eq([&own.id]);
        let unprotected = inside(network, &droplets).filter(would_lose_firewall).map(|droplet| droplet.id).collect_vec();
        unprotected.is_empty().ok_or_else(|| PROVIDER.refuse(format_args!("Droplets {}", unprotected.iter().format(", ")), Refusal::State("no other firewall stands in front of them")))?;
        self.client.delete([PATH, &own.id]).await
    }
}

// --- [OBSERVATIONS]

async fn firewalls_and_droplets(team: &Team) -> Result<(Vec<FirewallResponse>, Vec<Droplet>), ProviderError> {
    let (firewalls, droplets) = join(team.client.list([PATH], []), Natives::<Droplet>::rows(team, DROPLETS, None).try_collect()).await;
    Ok((firewalls?, droplets?))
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
        let open = own.rules().filter_map(FirewallRule::admitted).flatten().collect_vec();
        let whole = wanted.iter().copied().chain(open.iter().map(|rule| IngressRule { protocol: Protocol::Any, ..*rule }));
        let whole = whole.filter(|rule| rule.protocol.without(open.iter().filter(|held| held.source == rule.source).map(|held| held.protocol)).is_empty()).collect_vec();
        let others = open.iter().filter(|rule| !whole.iter().any(|whole| whole.covers(rule))).copied();
        NativeRule { mark: owner, traffic: Some(others.chain(whole.iter().copied()).collect()), text: own.name.clone(), .. }
    });
    let is_covered = own.is_some_and(|own| own.is_tagged(&tag)) && droplets.iter().all(|droplet| droplet.tags.contains(&tag));
    let held = Firewall::read(owner, others.chain(ours), wanted, |_| Some(0));
    let firewall = Firewall { exposes_machines: !is_covered, ..held };
    Observation::new(network, network, owner.map(Owner::Request), own.map_or(Condition::Ready, FirewallResponse::condition), firewall)
}

// --- [RULES]

fn rules(allowed: &BTreeSet<IngressRule>) -> Vec<Value> {
    let parts = allowed.iter().flat_map(|rule| rule.protocol.parts().into_iter().map(move |protocol| IngressRule { protocol, ..*rule }));
    let grouped = parts.collect::<BTreeSet<_>>().into_iter().chunk_by(|rule| rule.protocol);
    let described = grouped.into_iter().map(|(protocol, held)| {
        let (name, ports) = protocol.wire();
        let ports = ports.filter(|ports| *ports != Ports::ALL).map_or_else(|| "0".to_owned(), |ports| ports.to_string());
        json!({ "protocol": name, "ports": ports, "sources": { "addresses": held.map(|rule| rule.source).collect_vec() } })
    });
    described.collect()
}
