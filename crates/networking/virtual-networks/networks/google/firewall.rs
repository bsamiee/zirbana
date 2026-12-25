use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::firewall::{Allowed, Direction};
use google_cloud_compute_v1::model::firewalls::UpdateRequest;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Mutation, Native, Path};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Discovery, Observation, Operation, Owner, ProviderError, Submission, Supplier, present};

use super::{PROVIDER, by_network, mark, together, unless_made, within};
use crate::networks::part_name;
use crate::resources::{Firewall, IngressRule, Perimeter, Ports, Protocol};

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_PRIORITY: i32 = 1_000;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Firewall> for Project {
    fn list(&self) -> Discovery<'_, Firewall> { by_network(self, |native: &model::Firewall| native.network.as_deref(), |network, natives| vec![firewall(network, natives, None)]) }

    async fn recover(&self, wanted: &Perimeter<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        Ok(Some(firewall(wanted.network, &within::<model::Firewall>(self, wanted.network).await?, Some(owner))))
    }

    async fn create(&self, wanted: Perimeter<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        Ok(Submission::new(wanted.network, write(self, wanted.network, Some(owner), Some(&wanted)).await?))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Firewall>, wanted: &Perimeter<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        write(self, wanted.network, found.owning_request(), Some(wanted)).await
    }

    async fn delete(&self, found: &Observation<Firewall>, _: Uuid) -> Result<Option<Operation>, ProviderError> { write(self, &found.identity.id, found.owning_request(), None).await }
}

async fn write(project: &Project, network: &str, owner: Option<Uuid>, wanted: Option<&Perimeter<'_>>) -> Result<Option<Operation>, ProviderError> {
    let owner = owner.ok_or_else(|| PROVIDER.refuse(network, "its rules need an owner"))?;
    let natives = within::<model::Firewall>(project, network).await?;
    let held = firewall(network, &natives, Some(owner)).observed;
    let stated = parts(network, owner, wanted.map_or_default(|wanted| &(&held.ingress - &held.closes(wanted)) | &held.opens(wanted)));
    let own = natives.iter().filter(|native| mark(native.description.as_deref()) == Some(owner));
    let own = own.filter_map(|native| Some((native.name.as_deref()?, admitted(native)))).collect::<BTreeMap<_, _>>();
    let changed = stated.iter().filter(|(name, native)| own.get(name.as_str()) != Some(&admitted(native))).collect_vec();
    if changed.is_empty() {
        let dropped = own.keys().filter(|name| wanted.is_none_or(|wanted| wanted.closes) && !stated.contains_key(**name));
        together(dropped.map(async |name| present(model::Firewall::delete(Path { place: "", name }).submit(project).await))).await
    } else {
        let written = changed.into_iter().map(async |(name, native)| {
            if natives.iter().any(|other| other.name.as_ref() == Some(name)) {
                UpdateRequest::new().set_firewall(name).set_body(native.clone().set_name(name)).submit(project).await.map(Some)
            } else {
                unless_made(native.clone().insert(Path { place: "", name }).submit(project).await)
            }
        });
        together(written).await
    }
}

fn parts(network: &str, owner: Uuid, rules: BTreeSet<IngressRule>) -> BTreeMap<String, model::Firewall> {
    let grouped = rules.into_iter().chunk_by(|rule| (rule.protocol, rule.source.addr().is_ipv4()));
    let described = grouped.into_iter().map(|((protocol, is_ipv4), alike)| {
        let (name, ports) = match protocol {
            Protocol::Any => ("all", None),
            Protocol::Icmp => (if is_ipv4 { "icmp" } else { "58" }, None),
            Protocol::Tcp(ports) => ("tcp", Some(ports)),
            Protocol::Udp(ports) => ("udp", Some(ports)),
        };
        let allowed = Allowed::new().set_ip_protocol(name).set_ports(ports.filter(|ports| *ports != Ports::ALL).map(|ports| ports.to_string()));
        let native = model::Firewall::new().set_description(owner).set_network(network).set_source_ranges(alike.map(|rule| rule.source.to_string())).set_allowed([allowed]);
        (part_name(owner, format_args!("{protocol} over {}", if is_ipv4 { "IPv4" } else { "IPv6" })), native)
    });
    described.collect()
}

fn firewall(network: &str, natives: &[model::Firewall], asked: Option<Uuid>) -> Observation<Firewall> {
    let owner = natives.iter().filter_map(|native| mark(native.description.as_deref())).find(|owner| asked.is_none_or(|asked| asked == *owner));
    let priority = |native: &model::Firewall| native.priority.unwrap_or(DEFAULT_PRIORITY);
    let enforced = natives.iter().filter(|native| native.disabled != Some(true) && native.direction != Some(Direction::Egress));
    let denial = enforced.clone().filter(|native| !native.denied.is_empty()).map(priority).min();
    let rules = enforced.map(|native| {
        let mark = mark(native.description.as_deref());
        let is_certain = (mark.is_some() && mark == owner) || denial.is_none_or(|denial| priority(native) < denial);
        (mark, admitted(native).filter(|_| is_certain).ok_or_else(|| summary(native)))
    });
    Observation::new(network, network, owner.map(Owner::Request), true, Firewall::new(owner, None, rules))
}

fn admitted(native: &model::Firewall) -> Option<BTreeSet<IngressRule>> {
    let limits = [&native.source_tags, &native.source_service_accounts, &native.target_tags, &native.target_service_accounts, &native.destination_ranges];
    let is_open = native.disabled != Some(true) && native.denied.is_empty() && !native.source_ranges.is_empty() && limits.into_iter().all(Vec::is_empty);
    let rules = native.allowed.iter().filter(|_| is_open).map(|allowed| {
        let (ports, sources) = (allowed.ports.iter().map(String::as_str), native.source_ranges.iter().map(String::as_str));
        IngressRule::read(allowed.ip_protocol.as_deref()?, ports, sources)
    });
    rules.collect::<Option<Vec<_>>>().filter(|rules| !rules.is_empty()).map(|rules| rules.into_iter().flatten().collect())
}

fn summary(native: &model::Firewall) -> String {
    let action = if native.denied.is_empty() { "allow" } else { "deny" };
    let allowed = native.allowed.iter().map(|part| (&part.ip_protocol, &part.ports));
    let denied = native.denied.iter().map(|part| (&part.ip_protocol, &part.ports));
    let traffic = allowed.chain(denied).map(|(protocol, ports)| format!("{} {}", protocol.as_deref().unwrap_or_default(), ports.iter().format(" ")).trim_end().to_owned());
    let sources = native.source_ranges.iter().chain(&native.source_tags).chain(&native.source_service_accounts).format(", ");
    let targets = native.target_tags.iter().chain(&native.target_service_accounts).chain(&native.destination_ranges).format(", ");
    format!("{action} {} in {} from [{sources}] to [{targets}]", traffic.format(", "), native.name.as_deref().unwrap_or_default())
}
