use core::net::IpAddr;
use std::collections::BTreeSet;

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt};
use ipnet::IpNet;
use itertools::{Itertools, iproduct};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, Resource as Native, ResourceType, Revision, Subscription};
use zirbana_accounts::rest::Rest;
use zirbana_accounts::{Discovery, Observation, Operation, Owner, Progress, ProviderError, Refusal, Supplier};

use super::{NETWORKS, NativeSubnet, PROVIDER, SUBNETS, VirtualNetwork, attached, detach, edit, sibling};
use crate::networks::part_name;
use crate::resources::{Firewall, IngressRule, Perimeter, Ports, Protocol};

// --- [VALUES] --------------------------------------------------------------------------

const GROUPS: ResourceType = ResourceType { name: "networkSecurityGroups", ..NETWORKS };
const RULES: ResourceType = ResourceType { name: "networkSecurityGroups/securityRules", ..NETWORKS };

const EVERYWHERE: [&str; 2] = ["0.0.0.0/0", "::/0"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecurityGroup {
    provisioning_state: Option<PollerStatus>,
    #[serde(default)]
    security_rules: Vec<Native<SecurityRule>>,
    #[serde(default)]
    subnets: Vec<Reference>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecurityRule {
    description: Option<String>,
    direction: String,
    access: String,
    protocol: String,
    priority: u16,
    source_address_prefix: Option<String>,
    #[serde(default)]
    source_address_prefixes: Vec<String>,
    destination_port_range: Option<String>,
    #[serde(default)]
    destination_port_ranges: Vec<String>,
}

impl SecurityRule {
    fn read(&self) -> Result<Vec<IngressRule>, String> {
        let sources = self.source_address_prefix.iter().chain(&self.source_address_prefixes).filter(|source| !source.is_empty());
        let sources = sources.flat_map(|source| if matches!(source.as_str(), "*" | "Internet") { EVERYWHERE.to_vec() } else { vec![source.as_str()] }).collect_vec();
        let ports = self.destination_port_range.iter().chain(&self.destination_port_ranges).filter(|ports| !ports.is_empty()).collect_vec();
        let protocol = if self.protocol == "*" { Some(Protocol::Any) } else { self.protocol.parse().ok() };
        let rules = iproduct!(&sources, &ports).map(|(source, ports)| Some(IngressRule { protocol: protocol?, ports: Ports::read(ports)?, source: address(source)? }));
        let rules = rules.collect::<Option<Vec<_>>>().filter(|_| self.access.eq_ignore_ascii_case("Allow"));
        rules.ok_or_else(|| format!("{} {} {} from {}", self.access, self.protocol, ports.iter().format(","), sources.iter().format(",")))
    }

    fn marked(&self) -> Vec<(Option<Uuid>, Result<IngressRule, String>)> {
        let owner = self.description.as_deref().and_then(|mark| mark.parse().ok());
        self.read().map_or_else(|text| vec![(owner, Err(text))], |rules| rules.into_iter().map(|rule| (owner, Ok(rule))).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Firewall> for Subscription {
    fn list(&self) -> Discovery<'_, Firewall> { self.resources::<VirtualNetwork>(NETWORKS).and_then(async |native| firewall(self, native, None).await).boxed() }

    async fn recover(&self, wanted: &Perimeter<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        let native = self.client.resource::<VirtualNetwork>(&self.url(NETWORKS, wanted.network)?).await?;
        OptionFuture::from(native.map(|native| firewall(self, native, Some(owner)))).await.transpose()
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Firewall>, wanted: &Perimeter<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(&found.identity.id, "its rules need an owner"))?;
        let (held, group) = (&found.observed, sibling(self, GROUPS, owner)?);
        let Some(covered) = &held.subnets else {
            return self.client.change(Method::Put, &self.url(GROUPS, &group)?, Some(Revision::New), attempt, Some(&self.tracked(owner, json!({ "properties": {} }))?)).await;
        };
        if let Some((_, subnet)) = wanted.subnets.iter().find(|(range, _)| !covered.contains(*range)) {
            let guard = self.client.resource::<NativeSubnet>(&self.url(SUBNETS, subnet)?).await?.and_then(|native| attached(native.properties?.network_security_group.as_ref()));
            guard.is_none_or(|guard| guard == group).ok_or_else(|| PROVIDER.refuse(subnet, Refusal::State("the subnet has another network security group")))?;
            return edit(self, SUBNETS, subnet, "networkSecurityGroup", json!({ "id": group }), attempt).await;
        }
        let place = |rule| self.url(RULES, &format!("{group}/securityrules/{}", part_name(owner, rule)));
        if let Some(opened) = wanted.open.iter().find(|rule| !held.admits(rule)) {
            return self.client.change(Method::Put, &place(opened)?, Some(Revision::New), attempt, Some(&opening(self, owner, &group, *opened).await?)).await;
        }
        match wanted.close.intersection(&held.ingress).next() {
            Some(closed) => self.client.change(Method::Delete, &place(closed)?, None, attempt, None::<&Value>).await,
            None => Ok(None),
        }
    }

    async fn delete(&self, found: &Observation<Firewall>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        match found.owning_request() {
            Some(owner) => detach::<SecurityGroup>(self, GROUPS, &sibling(self, GROUPS, owner)?, "networkSecurityGroup", |group| group.subnets, attempt).await,
            None => Ok(None),
        }
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.progress(operation).await }
}

async fn firewall(account: &Subscription, native: Native<VirtualNetwork>, asked: Option<Uuid>) -> Result<Observation<Firewall>, ProviderError> {
    let (id, network) = native.id.zip(native.properties).ok_or_else(|| ProviderError::incomplete(PROVIDER, native.name.as_deref().unwrap_or("a virtual network")))?;
    let id = id.to_ascii_lowercase();
    let subnets = network.subnets.iter().map(Native::decode::<NativeSubnet>).collect::<Result<Vec<_>, _>>()?;
    let guarded = subnets.iter().map(|subnet| (subnet.prefixes(), attached(subnet.network_security_group.as_ref()))).collect_vec();
    let wanted = asked.map(|owner| sibling(account, GROUPS, owner)).transpose()?;
    let groups = join_all(guarded.iter().filter_map(|(_, group)| group.clone()).chain(wanted.clone()).unique().map(async |group| {
        let found = account.client.resource::<SecurityGroup>(&account.url(GROUPS, &group)?).await?;
        Ok(found.map(|found| (group, found)))
    }));
    let groups = groups.await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, ProviderError>>()?;
    let own = groups.iter().find(|(name, group)| wanted.as_ref().map_or_else(|| group.owner().and_then(|owner| owner.request()).is_some(), |wanted| wanted == name));
    let owner = asked.or_else(|| own?.1.owner()?.request());
    let covered = own.map(|(own, _)| guarded.iter().filter(|(_, group)| group.as_ref() == Some(own)).flat_map(|(ranges, _)| ranges.iter().copied()).collect::<BTreeSet<_>>());
    let ready = own.is_none_or(|(_, group)| group.properties.as_ref().and_then(|group| group.provisioning_state.as_ref()) == Some(&PollerStatus::Succeeded));
    let held = groups.iter().filter_map(|(_, group)| group.properties.as_ref()).flat_map(|group| &group.security_rules).filter_map(|rule| rule.properties.as_ref());
    let rules = held.filter(|rule| rule.direction.eq_ignore_ascii_case("Inbound")).flat_map(SecurityRule::marked);
    let immutable = network.resource_guid.map_or_else(|| id.clone(), |guid| guid.to_ascii_lowercase());
    Ok(Observation::new(id, immutable, owner.map(Owner::Request), ready, Firewall::new(owner, covered, rules)))
}

async fn opening(account: &Subscription, owner: Uuid, group: &str, IngressRule { protocol, ports, source }: IngressRule) -> Result<Value, ProviderError> {
    let found = account.client.resource::<SecurityGroup>(&account.url(GROUPS, group)?).await?.and_then(|group| group.properties);
    let found = found.ok_or_else(|| ProviderError::incomplete(PROVIDER, group))?;
    let taken = found.security_rules.iter().filter_map(|held| Some(held.properties.as_ref()?.priority)).collect::<BTreeSet<_>>();
    let priority = (100..=4096).find(|priority| !taken.contains(priority)).ok_or_else(|| PROVIDER.refuse(group, Refusal::State("the network security group has no free priority")))?;
    let ports = if ports == Ports::ALL { "*".to_owned() } else { format!("{}-{}", ports.first, ports.last) };
    let protocol = if protocol == Protocol::Any { "*".to_owned() } else { format!("{protocol:?}") };
    Ok(json!({ "properties": {
        "description": owner, "priority": priority, "direction": "Inbound", "access": "Allow", "protocol": protocol,
        "sourceAddressPrefix": source, "sourcePortRange": "*", "destinationAddressPrefix": "*", "destinationPortRange": ports
    } }))
}

fn address(source: &str) -> Option<IpNet> { source.parse().ok().or_else(|| source.parse::<IpAddr>().ok().map(IpNet::from)) }
