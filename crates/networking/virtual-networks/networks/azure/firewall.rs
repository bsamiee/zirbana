use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, Resource as Native, ResourceType, Revision, Subscription, failure, is_pending};
use zirbana_accounts::{Kind, Natives, Observation, Operation, Owner, ProviderError, Refusal, Submission};

use super::{NETWORKS, NativeSubnet, PROVIDER, VirtualNetwork, attached, observed, owner_of, refer, rewrite, sibling};
use crate::networks::{named, part_name};
use crate::resources::{Firewall, IngressRule, Perimeter, Protocol};

// --- [VALUES] --------------------------------------------------------------------------

const GROUPS: ResourceType = ResourceType { name: "networkSecurityGroups", ..NETWORKS };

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

impl SecurityGroup {
    fn read(&self, owner: Option<Uuid>) -> Firewall {
        let inbound = self.security_rules.iter().filter_map(|native| Some((native.name.as_deref().unwrap_or_default(), native.properties.as_ref()?)));
        let inbound = inbound.filter(|(_, rule)| rule.direction.eq_ignore_ascii_case("Inbound"));
        let denial = inbound.clone().filter(|(_, rule)| !rule.is_allowing()).map(|(_, rule)| rule.priority).min();
        let rules = inbound.map(|(name, rule)| {
            let mark = rule.mark();
            let is_certain = (mark.is_some() && mark == owner) || denial.is_none_or(|denial| rule.priority < denial);
            (mark, rule.admitted().filter(|_| is_certain).ok_or_else(|| format!("{name}: {rule}")))
        });
        Firewall::new(owner, None, rules)
    }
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
    source_port_range: Option<String>,
    #[serde(default)]
    source_port_ranges: Vec<String>,
    destination_address_prefix: Option<String>,
    #[serde(default)]
    destination_address_prefixes: Vec<String>,
    destination_port_range: Option<String>,
    #[serde(default)]
    destination_port_ranges: Vec<String>,
}

impl SecurityRule {
    fn mark(&self) -> Option<Uuid> { self.description.as_deref()?.parse().ok() }

    fn is_allowing(&self) -> bool { self.access.eq_ignore_ascii_case("Allow") }

    fn sources(&self) -> Vec<&str> { listed(self.source_address_prefix.as_ref(), &self.source_address_prefixes) }

    fn destinations(&self) -> Vec<&str> { listed(self.destination_address_prefix.as_ref(), &self.destination_address_prefixes) }

    fn ports(&self) -> Vec<&str> { listed(self.destination_port_range.as_ref(), &self.destination_port_ranges) }

    fn admitted(&self) -> Option<Vec<IngressRule>> {
        let is_from_any_port = matches!(listed(self.source_port_range.as_ref(), &self.source_port_ranges).as_slice(), ["*" | "0-65535"]);
        let is_to_any_machine = matches!(self.destinations().as_slice(), ["*" | "VirtualNetwork"]);
        IngressRule::read(&self.protocol, self.ports(), self.sources()).filter(|rules| !rules.is_empty() && self.is_allowing() && is_from_any_port && is_to_any_machine)
    }
}

impl fmt::Display for SecurityRule {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let named = |ranges: Vec<&str>| if ranges.is_empty() { "application security groups".to_owned() } else { ranges.join(",") };
        write!(line, "{} {} {} from {} to {}", self.access, self.protocol, self.ports().join(","), named(self.sources()), named(self.destinations()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Firewall {
    type Native = Native<Value>;

    const ENDPOINT: ResourceType = NETWORKS;
    const MARKS: bool = false;

    async fn observe(account: &Subscription, native: Native<Value>) -> Result<Observation<Self>, ProviderError> { firewall(account, native, None).await }

    async fn recover(account: &Subscription, wanted: &Perimeter<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let own = sibling(account, GROUPS, owner)?;
        OptionFuture::from(account.fetch(NETWORKS, wanted.network).await?.map(|native| firewall(account, native, Some(own)))).await.transpose()
    }

    async fn create(account: &Subscription, wanted: Perimeter<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let url = account.url(GROUPS, &named(owner))?;
        let body = account.tracked(owner, json!({ "properties": { "securityRules": governed(&wanted, owner, Vec::new())? } }))?;
        let operation = account.client.change(Method::Put, &url, Some(Revision::New), owner, Some(&body)).await?;
        Ok(Submission::new(wanted.network, operation))
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &Perimeter<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(&found.identity.id, "its rules need an owner"))?;
        let (held, group) = (&found.observed, sibling(account, GROUPS, owner)?);
        let is_ruled = held.opens(wanted).is_empty() && held.closes(wanted).is_empty();
        match wanted.subnets.iter().find(|(range, _)| is_ruled && !held.covers([*range])) {
            Some((_, subnet)) => refer(account, GROUPS, &group, subnet, true, attempt).await,
            None => rewrite(account, GROUPS, &group, "securityRules", attempt, |rows| governed(wanted, owner, rows)).await,
        }
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(&found.identity.id, "removing it needs an owner"))?;
        let url = account.url(GROUPS, &named(owner))?;
        let Some(group) = account.client.resource::<SecurityGroup>(&url).await? else { return Ok(None) };
        match group.properties.and_then(|held| attached(held.subnets.first())) {
            Some(subnet) => refer(account, GROUPS, &url.path().to_ascii_lowercase(), &subnet, false, attempt).await,
            None => account.client.change(Method::Delete, &url, group.etag.as_deref().map(Revision::Match), attempt, None::<&Value>).await,
        }
    }
}

async fn firewall(account: &Subscription, native: Native<Value>, asked: Option<String>) -> Result<Observation<Firewall>, ProviderError> {
    let subnets = native.decode::<VirtualNetwork>()?.subnets;
    let subnets = subnets.iter().map(Native::decode::<NativeSubnet>).collect::<Result<Vec<_>, _>>()?;
    let guards = subnets.iter().map(|subnet| attached(subnet.network_security_group.as_ref())).collect_vec();
    let own = asked.or_else(|| guards.iter().flatten().find(|guard| owner_of(guard).is_some()).cloned());
    let owner = own.as_deref().and_then(owner_of);
    let mark = owner.as_ref().and_then(Owner::request);
    let groups = join_all(guards.iter().flatten().chain(&own).unique().map(async |id| {
        let found = account.client.resource::<SecurityGroup>(&account.url(GROUPS, id)?).await?;
        Ok(found.and_then(|found| found.properties).map(|group| (id.clone(), (group.read(mark), group.provisioning_state))))
    }));
    let groups = groups.await.into_iter().filter_map(Result::transpose).collect::<Result<BTreeMap<_, _>, ProviderError>>()?;
    let group = own.as_ref().and_then(|id| groups.get(id));
    let covered = subnets.iter().zip(&guards).filter(|(_, guard)| group.is_some() && **guard == own).map(|(subnet, _)| subnet).collect_vec();
    let open = guards.iter().map(|guard| guard.as_ref().and_then(|id| groups.get(id)).map_or_default(|(held, _)| held.unmanaged.clone()));
    let unmanaged = open.reduce(|left, right| &left & &right).unwrap_or_default();
    let undecoded = groups.values().flat_map(|(held, _)| {
        let partial = held.unmanaged.difference(&unmanaged).map(|rule| format!("{rule} in some of the subnets"));
        held.undecoded.iter().cloned().chain(partial)
    });
    let undecoded = undecoded.collect();
    let firewall = Firewall { subnets: Some(covered.iter().flat_map(|subnet| subnet.prefixes()).collect()), ingress: group.map_or_default(|(held, _)| held.ingress.clone()), unmanaged, undecoded };
    let ready = group.is_none_or(|(_, state)| *state == Some(PollerStatus::Succeeded)) && !covered.iter().any(|subnet| subnet.provisioning_state.as_ref().is_some_and(is_pending));
    let failure = group.and_then(|(_, state)| failure(state.as_ref()));
    Ok(Observation { owner: owner.filter(|_| group.is_some()), ready, failure, ..observed(native, firewall)? })
}

fn governed(wanted: &Perimeter<'_>, owner: Uuid, held: Vec<Native<Value>>) -> Result<Vec<Value>, ProviderError> {
    let stated = wanted.ingress.iter().map(|rule| (part_name(owner, rule), rule)).collect::<BTreeMap<_, _>>();
    let held = held.into_iter().map(|native| Ok((native.decode::<SecurityRule>()?, native))).collect::<Result<Vec<_>, ProviderError>>()?;
    let is_replaced = |native: &Native<Value>| native.name.as_ref().is_some_and(|name| stated.contains_key(name));
    let kept = held.into_iter().filter(|(rule, native)| !is_replaced(native) && (!wanted.closes || rule.mark() != Some(owner))).collect_vec();
    let taken = kept.iter().map(|(rule, _)| rule.priority).collect::<BTreeSet<_>>();
    let mut free = (100..=4096).filter(|priority| !taken.contains(priority));
    let stated = stated.iter().map(|(name, rule)| {
        let priority = free.next().ok_or_else(|| PROVIDER.refuse(name, Refusal::State("the network security group has no free priority")))?;
        let (protocol, ports) = match rule.protocol {
            Protocol::Tcp(ports) => ("Tcp", ports.to_string()),
            Protocol::Udp(ports) => ("Udp", ports.to_string()),
            Protocol::Icmp => ("Icmp", "*".to_owned()),
            Protocol::Any => ("*", "*".to_owned()),
        };
        Ok(json!({ "name": name, "properties": {
            "description": owner, "priority": priority, "direction": "Inbound", "access": "Allow", "protocol": protocol,
            "sourceAddressPrefix": rule.source, "sourcePortRange": "*", "destinationAddressPrefix": "*", "destinationPortRange": ports
        } }))
    });
    kept.iter().map(|(_, native)| Ok(json!(native))).chain(stated).collect()
}

fn listed<'rule>(one: Option<&'rule String>, many: &'rule [String]) -> Vec<&'rule str> { one.into_iter().chain(many).map(String::as_str).filter(|held| !held.is_empty()).collect() }
