use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use futures::future::{OptionFuture, join_all};
use itertools::{Itertools, iproduct};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Resource as Native, ResourceType, Revision, Subscription, failure, is_pending};
use zirbana_accounts::{Kind, Natives, Observation, Operation, Owner, ProviderError, Refusal, Submission};

use super::{NETWORKS, NativeSubnet, PROVIDER, VirtualNetwork, attached, detach, observed, owner_of, refer, rewrite, sibling};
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
}

impl SecurityGroup {
    fn read(&self, owner: Option<Uuid>) -> Firewall {
        let inbound = self.security_rules.iter().filter_map(|native| Some((native.name.as_deref().unwrap_or_default(), native.properties.as_ref()?)));
        let inbound = inbound.filter(|(_, rule)| rule.direction.eq_ignore_ascii_case("Inbound")).collect_vec();
        let rules = inbound.iter().flat_map(|(name, rule)| {
            let mark = rule.mark();
            let is_effective = mark.is_some() && mark == owner || !inbound.iter().any(|(_, other)| other.cuts(rule));
            let admitted = rule.admitted().filter(|_| is_effective).map(|rules| rules.into_iter().map(Ok).collect_vec());
            admitted.unwrap_or_else(|| vec![Err(format!("{name}: {rule}"))]).into_iter().map(move |rule| (mark, rule))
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

    fn traffic(&self) -> Option<Vec<IngressRule>> { IngressRule::read(&self.protocol, self.ports(), self.sources()).filter(|rules| !rules.is_empty()) }

    fn admitted(&self) -> Option<Vec<IngressRule>> {
        let is_from_any_port = matches!(listed(self.source_port_range.as_ref(), &self.source_port_ranges).as_slice(), ["*" | "0-65535"]);
        let is_to_any_machine = matches!(self.destinations().as_slice(), ["*" | "VirtualNetwork"]);
        self.traffic().filter(|_| self.is_allowing() && is_from_any_port && is_to_any_machine)
    }

    fn cuts(&self, other: &Self) -> bool {
        let is_shared = || self.traffic().zip(other.traffic()).is_none_or(|(denied, allowed)| iproduct!(&denied, &allowed).any(|(denied, allowed)| meets(denied, allowed)));
        !self.is_allowing() && self.priority < other.priority && is_shared()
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
        match wanted.subnets.iter().find(|(range, _)| !held.covers([*range])) {
            _ if !held.opens(wanted).is_empty() || !held.closes(wanted).is_empty() => rewrite(account, GROUPS, &group, "securityRules", attempt, |rows| governed(wanted, owner, rows)).await,
            Some((_, subnet)) => refer(account, subnet, "networkSecurityGroup", &group, &json!({ "id": group }), attempt).await,
            None => Ok(None),
        }
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(&found.identity.id, "removing it needs an owner"))?;
        detach(account, GROUPS, &sibling(account, GROUPS, owner)?, "networkSecurityGroup", attempt).await
    }
}

async fn firewall(account: &Subscription, native: Native<Value>, own: Option<String>) -> Result<Observation<Firewall>, ProviderError> {
    let VirtualNetwork { resource_guid, subnets, .. } = native.decode()?;
    let subnets = subnets.iter().map(Native::decode::<NativeSubnet>).collect::<Result<Vec<_>, _>>()?;
    let guards = subnets.iter().map(|subnet| attached(subnet.network_security_group.as_ref())).collect_vec();
    let own = own.or_else(|| guards.iter().flatten().find(|guard| owner_of(guard).is_some()).cloned());
    let groups = join_all(guards.iter().flatten().chain(&own).unique().map(async |id| {
        let found = account.client.resource::<SecurityGroup>(&account.url(GROUPS, id)?).await?;
        Ok(found.and_then(|found| found.properties).map(|group| (id.clone(), group)))
    }));
    let groups = groups.await.into_iter().filter_map(Result::transpose).collect::<Result<BTreeMap<_, _>, ProviderError>>()?;
    let own = own.and_then(|id| groups.get_key_value(&id));
    let owner = own.and_then(|(id, _)| owner_of(id));
    let read = groups.iter().map(|(id, group)| (id, group.read(owner.as_ref().and_then(Owner::request)))).collect::<BTreeMap<_, _>>();
    let is_own = |guard: &Option<String>| own.is_some_and(|(id, _)| guard.as_ref() == Some(id));
    let covered = subnets.iter().zip(&guards).filter(|(_, guard)| is_own(guard)).map(|(subnet, _)| subnet).collect_vec();
    let is_attached = covered.iter().all(|subnet| !subnet.provisioning_state.as_ref().is_some_and(is_pending));
    let shared = guards.iter().map(|guard| guard.as_ref().and_then(|id| read.get(id)).map_or_default(|held| held.unmanaged.clone())).reduce(|left, right| &left & &right).unwrap_or_default();
    let undecoded = read.values().flat_map(|held| {
        let partial = held.unmanaged.difference(&shared).map(|rule| format!("{rule} in some of the subnets"));
        held.undecoded.iter().cloned().chain(partial)
    });
    let firewall = Firewall {
        subnets: Some(covered.iter().flat_map(|subnet| subnet.prefixes()).collect()),
        ingress: own.and_then(|(id, _)| read.get(id)).map_or_default(|held| held.ingress.clone()),
        unmanaged: shared.clone(),
        undecoded: undecoded.collect(),
    };
    let state = own.map(|(_, group)| group.provisioning_state.as_ref());
    let ready = state.is_none_or(|state| state == Some(&PollerStatus::Succeeded)) && is_attached;
    Ok(Observation { owner, ready, failure: failure(state.flatten()), ..observed(native, resource_guid, None, firewall)? })
}

fn governed(wanted: &Perimeter<'_>, owner: Uuid, held: Vec<Native<Value>>) -> Result<Vec<Value>, ProviderError> {
    let held = held.into_iter().map(|native| Ok((native.decode::<SecurityRule>()?, native))).collect::<Result<Vec<_>, ProviderError>>()?;
    let own = held.iter().filter(|(rule, _)| rule.mark() == Some(owner)).filter_map(|(rule, _)| rule.admitted()).flatten().collect::<BTreeSet<_>>();
    let opened = (&wanted.ingress - &own).into_iter().map(|rule| (part_name(owner, rule), rule)).collect::<BTreeMap<_, _>>();
    let is_kept = |(rule, native): &(SecurityRule, Native<Value>)| {
        let is_stated = || rule.admitted().is_some_and(|rules| rules.iter().all(|admitted| wanted.ingress.contains(admitted)));
        rule.mark() != Some(owner) || (!wanted.closes || is_stated()) && !native.name.as_ref().is_some_and(|name| opened.contains_key(name))
    };
    let kept = held.into_iter().filter(is_kept).collect_vec();
    let taken = kept.iter().map(|(rule, _)| rule.priority).collect::<BTreeSet<_>>();
    let mut free = (100..=4096).filter(|priority| !taken.contains(priority));
    let stated = opened.iter().map(|(name, rule)| {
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

fn meets(left: &IngressRule, right: &IngressRule) -> bool {
    let is_one_protocol = match (left.protocol, right.protocol) {
        (Protocol::Any, _) | (_, Protocol::Any) | (Protocol::Icmp, Protocol::Icmp) => true,
        (Protocol::Tcp(left), Protocol::Tcp(right)) | (Protocol::Udp(left), Protocol::Udp(right)) => left.first <= right.last && right.first <= left.last,
        _ => false,
    };
    is_one_protocol && (left.source.contains(&right.source) || right.source.contains(&left.source))
}
