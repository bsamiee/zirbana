use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::TryStreamExt;
use google_cloud_compute_v1::client::Firewalls;
use google_cloud_compute_v1::model::Firewall;
use google_cloud_compute_v1::model::firewall::{Allowed, Direction};
use google_cloud_gax::options::RequestOptionsBuilder;
use google_cloud_gax::paginator::ItemPaginator;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Location, resource_path};
use zirbana_accounts::{Operation, ProviderError};

use super::{Networks, PROVIDER};
use crate::internet_access::{IngressProvider, IngressRule, InternetAccess};
use crate::networks::{Network, NetworkSpec, prefix_name};

// --- [TYPES] ---------------------------------------------------------------------------

type Traffic = (BTreeSet<String>, BTreeMap<String, BTreeSet<String>>);

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl IngressProvider for Networks {
    async fn internet_access(&self, network: &Network, spec: &NetworkSpec, owner: &str) -> Result<InternetAccess, ProviderError> {
        let held = self.rules(&self.firewalls().await?, network).await?;
        let name = internal_name(owner);
        let is_internal = |rule: &Firewall| rule.name.as_ref() == Some(&name) && is_owned(rule, owner);
        let (managed, unmanaged): (Vec<_>, Vec<_>) = held.iter().filter(|rule| !is_internal(rule)).partition(|rule| is_owned(rule, owner));
        let private = within(spec);
        let internal = held.iter().find(|rule| is_internal(rule));
        let configured = private.as_ref().map_or_else(|| internal.is_none(), |private| internal.and_then(traffic).as_ref() == Some(private));
        let ready = configured && managed.iter().all(|rule| admitted(rule).is_some());
        let ingress = |rules: Vec<&Firewall>| rules.into_iter().filter_map(admitted).flatten().collect();
        Ok(InternetAccess { ready, ingress: ingress(managed), unmanaged: ingress(unmanaged) })
    }

    async fn open(&self, network: &Network, spec: &NetworkSpec, ingress: &BTreeSet<IngressRule>, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let firewalls = self.firewalls().await?;
        let mut held = self.rules(&firewalls, network).await?.into_iter().filter(|rule| is_owned(rule, owner)).filter_map(|rule| Some((rule.name.clone()?, rule))).collect::<BTreeMap<_, _>>();
        let public = ingress.iter().map(|rule| (rule.source, (rule.protocol.to_string(), rule.port.to_string()))).into_group_map();
        let public =
            public.into_iter().map(|(source, ports)| (prefix_name(owner, source), (BTreeSet::from([source.to_string()]), ports.into_iter().into_grouping_map().collect().into_iter().collect())));
        for (name, desired) in iter::chain(within(spec).map(|rules| (internal_name(owner), rules)), public) {
            let found = held.remove(&name);
            if found.as_ref().and_then(traffic).as_ref() == Some(&desired) {
                continue;
            }
            let (sources, traffic) = desired;
            let allowed = traffic.into_iter().map(|(protocol, ports)| Allowed::new().set_ip_protocol(protocol).set_ports(ports));
            let body = Firewall::new().set_name(&name).set_description(owner).set_network(&network.id).set_source_ranges(sources).set_allowed(allowed);
            let request = Uuid::new_v5(&request, name.as_bytes());
            let answer = match found {
                Some(_) => firewalls.update().set_project(&self.project).set_firewall(&name).set_request_id(request.to_string()).with_idempotency(true).set_body(body).send().await,
                None => firewalls.insert().set_project(&self.project).set_request_id(request.to_string()).with_idempotency(true).set_body(body).send().await,
            };
            return self.submitted(&Location::Global, answer, "change the network's firewall rule").map(Some);
        }
        self.delete_rule(&firewalls, held.into_keys().next(), request).await
    }

    async fn close(&self, network: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let firewalls = self.firewalls().await?;
        let held = self.rules(&firewalls, network).await?.into_iter().find(|rule| is_owned(rule, owner));
        self.delete_rule(&firewalls, held.and_then(|rule| rule.name), request).await
    }
}

impl Networks {
    async fn rules(&self, firewalls: &Firewalls, network: &Network) -> Result<Vec<Firewall>, ProviderError> {
        let listed = firewalls.list().set_project(&self.project).by_item().into_stream().try_collect::<Vec<_>>().await.map_err(ProviderError::sdk(PROVIDER, "list the network's firewall rules"))?;
        Ok(listed.into_iter().filter(|rule| rule.network.as_deref().is_some_and(|link| resource_path(link) == network.id)).collect())
    }

    async fn delete_rule(&self, firewalls: &Firewalls, name: Option<String>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Some(name) = name else { return Ok(None) };
        let request = Uuid::new_v5(&request, name.as_bytes());
        let answer = firewalls.delete().set_project(&self.project).set_firewall(&name).set_request_id(request.to_string()).with_idempotency(true).send().await;
        self.submitted(&Location::Global, answer, "delete the network's firewall rule").map(Some)
    }

    async fn firewalls(&self) -> Result<Firewalls, ProviderError> { self.client.open(async |credentials| Firewalls::builder().with_credentials(credentials).build().await).await }
}

fn internal_name(owner: &str) -> String { format!("{owner}-internal") }

fn is_owned(rule: &Firewall, owner: &str) -> bool { rule.description.as_deref() == Some(owner) }

fn within(spec: &NetworkSpec) -> Option<Traffic> {
    let ranges = if spec.subnets.is_empty() { &spec.prefixes } else { &spec.subnets };
    let sources = ranges.iter().filter(|prefix| prefix.addr().is_ipv4()).map(|prefix| prefix.trunc().to_string()).collect::<BTreeSet<_>>();
    (!sources.is_empty()).then(|| (sources, BTreeMap::from([("all".to_owned(), BTreeSet::new())])))
}

fn traffic(rule: &Firewall) -> Option<Traffic> {
    let applies = rule.disabled != Some(true)
        && rule.direction.as_ref().is_none_or(|direction| *direction == Direction::Ingress)
        && rule.denied.is_empty()
        && rule.source_tags.is_empty()
        && rule.source_service_accounts.is_empty()
        && rule.target_tags.is_empty()
        && rule.target_service_accounts.is_empty();
    let allowed = rule.allowed.iter().map(|allowed| (allowed.ip_protocol.clone().unwrap_or_default(), allowed.ports.iter().cloned().collect()));
    applies.then(|| (rule.source_ranges.iter().cloned().collect(), allowed.collect()))
}

fn admitted(rule: &Firewall) -> Option<Vec<IngressRule>> {
    let (sources, traffic) = traffic(rule)?;
    traffic
        .iter()
        .flat_map(|(protocol, ports)| {
            ports.iter().cartesian_product(&sources).map(move |(port, source)| Some(IngressRule { protocol: protocol.parse().ok()?, port: port.parse().ok()?, source: source.parse().ok()? }))
        })
        .collect()
}
