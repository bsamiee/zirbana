use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::firewall::{Allowed, Direction};
use google_cloud_compute_v1::model::firewalls::UpdateRequest;
use ipnet::IpNet;
use itertools::{Itertools, iproduct};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Mutation, Native, Path, described, resource_path};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Discovery, Observation, Operation, Owner, Progress, ProviderError, Supplier};

use super::PROVIDER;
use crate::networks::{named, part_name};
use crate::resources::{Firewall, IngressRule, Perimeter, Ports, Protocol};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Firewall> for Project {
    fn list(&self) -> Discovery<'_, Firewall> {
        let grouped = stream::once(model::Firewall::list(self, None).try_collect::<Vec<_>>()).map_ok(|rules| {
            let networks = rules.into_iter().into_group_map_by(|rule| network_of(rule).to_owned());
            stream::iter(networks.into_iter().map(|(network, held)| Ok(firewall(&network, &held, None))).collect_vec())
        });
        grouped.try_flatten().boxed()
    }

    async fn recover(&self, wanted: &Perimeter<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        Ok(Some(firewall(wanted.network, &within(self, wanted.network).await?, Some(owner))))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Firewall>, wanted: &Perimeter<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (network, held) = (found.identity.id.as_str(), &found.observed);
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(network, "its rules need an owner"))?;
        let native = |sources: Vec<String>, allowed: Allowed| model::Firewall::new().set_description(owner).set_network(network).set_source_ranges(sources).set_allowed([allowed]);
        if !held.covers(&wanted.subnets) {
            let name = named(owner);
            let covered = held.subnets.iter().flatten().chain(wanted.subnets.keys()).map(|range| range.trunc().to_string()).unique().collect();
            let (path, body) = (Path { place: "", name: &name }, native(covered, Allowed::new().set_ip_protocol("all")));
            return match model::Firewall::read(self, path).await? {
                Some(_) => UpdateRequest::new().set_firewall(&name).set_body(body.set_name(&name)).submit(self, attempt).await,
                None => body.insert(path).submit(self, attempt).await,
            }
            .map(Some);
        }
        let opened = wanted.open.iter().find(|rule| !held.admits(rule));
        match (opened, wanted.close.intersection(&held.ingress).next()) {
            (Some(opened), _) => {
                let IngressRule { protocol, ports, source } = *opened;
                let ports = (ports != Ports::ALL && matches!(protocol, Protocol::Tcp | Protocol::Udp)).then(|| format!("{}-{}", ports.first, ports.last));
                let allowed = Allowed::new().set_ip_protocol(if protocol == Protocol::Any { "all".to_owned() } else { protocol.to_string() }).set_ports(ports);
                let name = part_name(owner, opened);
                native(vec![source.to_string()], allowed).insert(Path { place: "", name: &name }).submit(self, Uuid::new_v5(&attempt, name.as_bytes())).await.map(Some)
            }
            (None, Some(closed)) => close(self, &part_name(owner, closed), attempt).await.map(Some),
            (None, None) => Ok(None),
        }
    }

    async fn delete(&self, found: &Observation<Firewall>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let held = within(self, &found.identity.id).await?;
        match held.iter().find(|rule| found.owner.is_some() && described(rule.description.as_deref()) == found.owner).and_then(|rule| rule.name.as_deref()) {
            Some(name) => close(self, name, request).await.map(Some),
            None => Ok(None),
        }
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
}

async fn within(account: &Project, network: &str) -> Result<Vec<model::Firewall>, ProviderError> {
    model::Firewall::list(account, None).try_filter(|rule| core::future::ready(network_of(rule) == network)).try_collect().await
}

async fn close(account: &Project, name: &str, attempt: Uuid) -> Result<Operation, ProviderError> {
    model::Firewall::delete(Path { place: "", name }).submit(account, Uuid::new_v5(&attempt, name.as_bytes())).await
}

fn firewall(network: &str, rules: &[model::Firewall], asked: Option<Uuid>) -> Observation<Firewall> {
    let owner = asked.or_else(|| rules.iter().find_map(mark));
    let (internal, name) = ([Allowed::new().set_ip_protocol("all")], owner.map(named));
    let own = rules.iter().find(|rule| name.is_some() && rule.name == name && rule.disabled != Some(true) && rule.allowed == internal);
    let covered = own.map(|rule| rule.source_ranges.iter().filter_map(|range| range.parse().ok()).collect::<BTreeSet<_>>());
    let is_inbound = |rule: &&model::Firewall| rule.disabled != Some(true) && rule.direction.as_ref().is_none_or(|direction| *direction == Direction::Ingress);
    let inbound = rules.iter().filter(|rule| name.is_none() || rule.name != name).filter(is_inbound);
    let decoded = inbound.flat_map(|rule| decode(rule).map_or_else(|text| vec![(mark(rule), Err(text))], |allowed| allowed.into_iter().map(|held| (mark(rule), Ok(held))).collect()));
    Observation::new(network, network, owner.map(Owner::Request), true, Firewall::new(owner, covered, decoded))
}

fn mark(rule: &model::Firewall) -> Option<Uuid> { rule.description.as_deref()?.parse().ok() }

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

fn network_of(rule: &model::Firewall) -> &str { rule.network.as_deref().map_or_default(resource_path) }
