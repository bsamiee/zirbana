use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::firewall::{Allowed, Direction};
use google_cloud_compute_v1::model::firewalls::UpdateRequest;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::google::{Mutation, Project};
use zirbana_accounts::{Discovery, Guarantees, Idempotency, MutationBatch, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Supplier};

use super::policies::{EffectiveFirewall, effective};
use super::{PROVIDER, discover_by_network, insert, list_in_network, mark, remove};
use crate::networks::part_name;
use crate::resources::{Firewall, FirewallRequest, INTERNET, IngressRule, NativeRule, Protocol, Verdict};

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_PRIORITY: i32 = 1_000;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Firewall> for Project {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Firewall> {
        discover_by_network(
            self,
            |native: &model::Firewall| native.network.as_deref(),
            |network, natives| vec![firewall(network, &[EffectiveFirewall { rules: natives.to_vec(), policies: Vec::new() }], None, const { &BTreeSet::new() })],
        )
    }

    async fn find_order(&self, wanted: &FirewallRequest<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        Ok(Some(firewall(wanted.network, &effective(self, wanted).await?, Some(owner), &wanted.ingress)))
    }

    async fn apply(&self, _: &Observation<Firewall>, wanted: &FirewallRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let effective = effective(self, wanted).await?;
        let managed = firewall(wanted.network, &effective, Some(wanted.owner), const { &BTreeSet::new() }).observed.managed(wanted);
        let natives = effective.first().map_or_default(|effective| effective.rules.as_slice());
        write(self, natives, parts(wanted.network, wanted.owner, managed), wanted.owner, wanted.closes).await
    }

    async fn delete(&self, found: &Observation<Firewall>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        write(self, &list_in_network(self, &found.identity.id).await?, BTreeMap::new(), PROVIDER.owner(found)?, true).await
    }
}

async fn write(project: &Project, natives: &[model::Firewall], stated: BTreeMap<String, model::Firewall>, owner: Uuid, closes: bool) -> Result<Option<Operation>, ProviderError> {
    let own = natives
        .iter()
        .filter_map(|native| {
            let name = native.name.as_deref()?;
            match ingress_owner(native) {
                Some(mark) if mark == owner => Some(Ok((name, (native.priority, admitted(native))))),
                _ if stated.contains_key(name) => Some(Err(PROVIDER.refuse(name, Refusal::Foreign))),
                _ => None,
            }
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let changed = stated.iter().filter(|(name, native)| own.get(name.as_str()).map(|(_, rules)| rules) != Some(&admitted(native))).collect_vec();
    let sent = if changed.is_empty() {
        let dropped = own.keys().filter(|name| closes && !stated.contains_key(**name));
        MutationBatch::default().then(dropped.map(|name| remove::<model::Firewall>(project, name))).await
    } else {
        let written = changed.into_iter().map(async |(name, native)| {
            if let Some((priority, _)) = own.get(name.as_str()) {
                let body = native.clone().set_name(name).set_priority(priority.unwrap_or(DEFAULT_PRIORITY));
                UpdateRequest::new().set_firewall(name).set_body(body).submit(project).await.map(Some)
            } else {
                insert(project, name, native.clone()).await
            }
        });
        MutationBatch::default().then(written).await
    };
    sent.map(|sent| sent.operation)
}

fn ingress_owner(native: &model::Firewall) -> Option<Uuid> { mark(native.description.as_deref()).filter(|_| native.direction != Some(Direction::Egress)) }

fn rule_name(owner: Uuid, protocol: Protocol, is_ipv4: bool) -> String { part_name(owner, format_args!("{protocol} over {}", if is_ipv4 { "IPv4" } else { "IPv6" })) }

fn parts(network: &str, owner: Uuid, rules: BTreeSet<IngressRule>) -> BTreeMap<String, model::Firewall> {
    let grouped = rules.into_iter().chunk_by(|rule| (rule.protocol, rule.source.addr().is_ipv4()));
    let described = grouped.into_iter().map(|((protocol, is_ipv4), alike)| {
        let (name, ports) = match protocol {
            Protocol::Any => ("all", None),
            Protocol::Icmp => (if is_ipv4 { "icmp" } else { "58" }, None),
            Protocol::Tcp(ports) => ("tcp", Some(ports)),
            Protocol::Udp(ports) => ("udp", Some(ports)),
        };
        let allowed = Allowed::new().set_ip_protocol(name).set_ports(ports.map(|ports| ports.to_string()));
        let native = model::Firewall::new().set_description(owner).set_network(network).set_source_ranges(alike.map(|rule| rule.source.to_string())).set_allowed([allowed]);
        (rule_name(owner, protocol, is_ipv4), native)
    });
    described.collect()
}

fn firewall(network: &str, effective: &[EffectiveFirewall], asked: Option<Uuid>, wanted: &BTreeSet<IngressRule>) -> Observation<Firewall> {
    let natives = effective.first().map_or_default(|effective| effective.rules.as_slice());
    let owner = natives.iter().filter_map(ingress_owner).find(|owner| asked.is_none_or(|asked| asked == *owner));
    let priorities =
        natives.iter().filter(|native| owner.is_some() && ingress_owner(native) == owner).filter_map(|native| Some((native.name.as_deref()?, native.priority?))).collect::<BTreeMap<_, _>>();
    let precedence = |rule: &IngressRule| {
        let priority = owner.and_then(|owner| priorities.get(rule_name(owner, rule.protocol, rule.source.addr().is_ipv4()).as_str()));
        Some(priority.copied().unwrap_or(DEFAULT_PRIORITY))
    };
    let enforced = natives.iter().filter(|native| native.disabled != Some(true) && native.direction != Some(Direction::Egress));
    let rules = enforced.map(|native| NativeRule {
        mark: mark(native.description.as_deref()),
        precedence: native.priority.unwrap_or(DEFAULT_PRIORITY),
        verdict: if native.denied.is_empty() { Verdict::Allow } else { Verdict::Deny },
        traffic: traffic(native),
        text: summary(native),
        ..
    });
    let rules = rules.collect_vec();
    let firewall = Firewall::across(effective.iter().map(|effective| Firewall::read(owner, rules.iter().chain(&effective.policies).cloned(), wanted, precedence)));
    Observation { failure: firewall.obstacle(wanted), ..Observation::new(network, network, owner.map(Owner::Request), true, firewall) }
}

fn admitted(native: &model::Firewall) -> Option<BTreeSet<IngressRule>> { traffic(native).filter(|_| native.denied.is_empty()) }

fn traffic(native: &model::Firewall) -> Option<BTreeSet<IngressRule>> {
    let limits = [&native.source_tags, &native.source_service_accounts, &native.target_tags, &native.target_service_accounts, &native.destination_ranges];
    (native.disabled != Some(true) && native.direction != Some(Direction::Egress) && limits.into_iter().all(Vec::is_empty)).then_some(())?;
    let default = native.source_ranges.is_empty().then(|| INTERNET[0].to_string());
    let sources = native.source_ranges.iter().chain(&default).map(String::as_str);
    let rules = decided(native).map(|(protocol, ports)| IngressRule::read(protocol, ports.iter().map(String::as_str), sources.clone()));
    rules.collect::<Option<Vec<_>>>().map(|rules| rules.into_iter().flatten().collect::<BTreeSet<_>>()).filter(|rules| !rules.is_empty())
}

fn decided(native: &model::Firewall) -> impl Iterator<Item = (&str, &[String])> {
    let allowed = native.allowed.iter().map(|part| (&part.ip_protocol, &part.ports));
    let denied = native.denied.iter().map(|part| (&part.ip_protocol, &part.ports));
    allowed.chain(denied).map(|(protocol, ports)| (protocol.as_deref().unwrap_or_default(), ports.as_slice()))
}

fn summary(native: &model::Firewall) -> String {
    let action = if native.denied.is_empty() { "allow" } else { "deny" };
    let traffic = decided(native).map(|(protocol, ports)| format!("{protocol} {}", ports.iter().format(" ")).trim_end().to_owned());
    let sources = native.source_ranges.iter().chain(&native.source_tags).chain(&native.source_service_accounts).format(", ");
    let targets = native.target_tags.iter().chain(&native.target_service_accounts).chain(&native.destination_ranges).format(", ");
    format!("{action} {} in {} from [{sources}] to [{targets}]", traffic.format(", "), native.name.as_deref().unwrap_or_default())
}
