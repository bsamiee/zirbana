use std::collections::{BTreeMap, BTreeSet};

use futures::TryStreamExt;
use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::firewall::{Allowed, Direction};
use google_cloud_compute_v1::model::firewalls::UpdateRequest;
use ipnet::IpNet;
use itertools::{Itertools, iproduct};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Mutation, Native, Path, described, resource_path};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Lookup, Observation, Operation, Owner, ProviderError};

use super::{NAME, Request};
use crate::networks::{named_rules, rule_name};
use crate::resources::{Firewall, IngressRule, Ports, Protocol, Resource};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn list(account: &Project) -> Result<Vec<model::Firewall>, ProviderError> { model::Firewall::list(account, None).try_collect().await }

pub(super) async fn read(account: &Project, request: &Request<'_>, subnets: &BTreeMap<IpNet, &str>) -> Result<Observation<Resource>, ProviderError> {
    let network = request.network_id();
    let held = list(account).await?.into_iter().filter(|rule| network_of(rule) == network).collect_vec();
    let name = request.lookup().name(NAME);
    let internal = held.iter().find(|rule| rule.name.as_deref() == Some(&*name));
    let (sources, allowed) = within(subnets);
    let ready = internal.is_some_and(|rule| rule.source_ranges.iter().sorted().eq(sources.iter().sorted()) && rule.allowed == allowed && rule.disabled != Some(true));
    let id = internal.and_then(|rule| rule.id).map_or_else(|| name.to_string(), |id| id.to_string());
    let observed = firewall(network, held.iter().filter(|rule| rule.name.as_deref() != Some(&*name)), Some(request.owner));
    Ok(Observation::new(name, id, Some(Owner::Request(request.owner)), ready, observed.into()))
}

pub(super) async fn put(account: &Project, request: &Request<'_>, subnets: &BTreeMap<IpNet, &str>, found: Option<&Observation<Resource>>, attempt: Uuid) -> Result<Operation, ProviderError> {
    let name = request.lookup().name(NAME);
    let (sources, allowed) = within(subnets);
    let body = model::Firewall::new().set_description(request.owner).set_network(request.network_id()).set_source_ranges(sources).set_allowed(allowed);
    match found.filter(|found| found.identity.id != found.identity.immutable) {
        Some(_) => UpdateRequest::new().set_firewall(&*name).set_body(body.set_name(&*name)).submit(account, attempt).await,
        None => body.insert(Path { place: "", name: &name }).submit(account, attempt).await,
    }
}

pub(super) async fn open(account: &Project, request: &Request<'_>, rule: IngressRule, attempt: Uuid) -> Result<Operation, ProviderError> {
    let IngressRule { protocol, ports, source } = rule;
    let allowed = Allowed::new().set_ip_protocol(if protocol == Protocol::Any { "all".to_owned() } else { protocol.to_string() });
    let ports = (ports != Ports::ALL && matches!(protocol, Protocol::Tcp | Protocol::Udp)).then(|| format!("{}-{}", ports.first, ports.last));
    let body = model::Firewall::new().set_description(request.owner).set_network(request.network_id()).set_source_ranges([source.to_string()]);
    body.set_allowed([allowed.set_ports(ports)]).insert(Path { place: "", name: &rule_name(request.owner, rule) }).submit(account, attempt).await
}

pub(super) async fn close(account: &Project, name: &str, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    match model::Firewall::delete(Path { place: "", name }).submit(account, Uuid::new_v5(&attempt, name.as_bytes())).await {
        Err(error) if error.status().is_some_and(|status| status.as_u16() == 404) => Ok(None),
        answer => answer.map(Some),
    }
}

pub(super) async fn delete(account: &Project, owner: Uuid, firewall: &Firewall, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let internal = Lookup::Owner(owner).name(NAME).into_owned();
    for name in firewall.ingress.iter().map(|rule| rule_name(owner, rule)).chain([internal]) {
        let operation = close(account, &name, attempt).await?;
        if operation.is_some() {
            return Ok(operation);
        }
    }
    Ok(None)
}

pub(super) fn firewalls(rules: Vec<model::Firewall>) -> Vec<Observation<Resource>> {
    let networks = rules.into_iter().into_group_map_by(|rule| network_of(rule).to_owned());
    let described = networks.into_iter().map(|(network, held)| {
        let owner = held.iter().find_map(|rule| described(rule.description.as_deref()));
        let own = if let Some(Owner::Request(owner)) = &owner { Some(*owner) } else { None };
        Observation::new(&network, &network, owner, true, firewall(&network, held.iter(), own).into())
    });
    described.collect()
}

fn firewall<'rule>(network: &str, rules: impl Iterator<Item = &'rule model::Firewall>, owner: Option<Uuid>) -> Firewall {
    let inbound = rules.filter(|rule| rule.disabled != Some(true) && rule.direction.as_ref().is_none_or(|direction| *direction == Direction::Ingress));
    Firewall::new(Some(network.to_owned()), inbound.flat_map(|native| named_rules(owner, native.name.as_deref(), decode(native))))
}

fn decode(native: &model::Firewall) -> Result<Vec<IngressRule>, String> {
    let is_plain = native.denied.is_empty() && native.source_tags.is_empty() && native.source_service_accounts.is_empty() && native.target_tags.is_empty() && native.target_service_accounts.is_empty();
    let allowed = native.allowed.iter().map(|allowed| {
        let protocol = match allowed.ip_protocol.as_deref()? {
            "all" => Protocol::Any,
            "1" => Protocol::Icmp,
            "6" => Protocol::Tcp,
            "17" => Protocol::Udp,
            name => name.parse().ok()?,
        };
        let ports = if allowed.ports.is_empty() { Some(vec![Ports::ALL]) } else { allowed.ports.iter().map(|ports| Ports::read(ports)).collect() };
        Some(ports?.into_iter().map(move |ports| (protocol, ports)))
    });
    let allowed = allowed.collect::<Option<Vec<_>>>().map(|allowed| allowed.into_iter().flatten().collect_vec());
    let sources = native.source_ranges.iter().map(|source| source.parse().ok()).collect::<Option<Vec<IpNet>>>();
    let rules = allowed.zip(sources).filter(|_| is_plain).map(|(allowed, sources)| iproduct!(allowed, sources).map(|((protocol, ports), source)| IngressRule { protocol, ports, source }).collect());
    rules.ok_or_else(|| {
        let action = if native.denied.is_empty() { "allow" } else { "deny" };
        let origins = native.source_ranges.iter().chain(&native.source_tags).chain(&native.source_service_accounts).format(", ");
        let targets = native.target_tags.iter().chain(&native.target_service_accounts).format(", ");
        format!("{action} {} from {origins} to [{targets}]", native.name.as_deref().unwrap_or_default())
    })
}

fn within(subnets: &BTreeMap<IpNet, &str>) -> (BTreeSet<String>, Vec<Allowed>) { (subnets.keys().map(|prefix| prefix.trunc().to_string()).collect(), vec![Allowed::new().set_ip_protocol("all")]) }

fn network_of(rule: &model::Firewall) -> &str { rule.network.as_deref().map_or_default(resource_path) }
