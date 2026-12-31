use core::mem;
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream::BoxStream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, ResourceIndex, ResourceType, Subscription};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Lookup, Natives, Observation, Operation, Owner, Ownership, ProviderError, Refusal, azure};

use super::{NETWORKS, NativeSubnet, PROVIDER, VirtualNetwork, attach, attached, observed, owned, reference, sibling_resource_id};
use crate::networks::part_name;
use crate::resources::{Firewall, FirewallRequest, IngressRule, NativeRule, Protocol, Verdict};

// --- [VALUES] --------------------------------------------------------------------------

const GROUPS: ResourceType = ResourceType { name: "networkSecurityGroups", ..NETWORKS };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecurityGroup {
    #[serde(default)]
    security_rules: Vec<azure::Resource<SecurityRule>>,
    #[serde(default)]
    subnets: Vec<Reference>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
enum Direction {
    #[default]
    Inbound,
    #[serde(other)]
    Outbound,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
enum Access {
    #[default]
    Allow,
    #[serde(other)]
    Deny,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SecurityRule {
    description: Option<String>,
    direction: Direction,
    access: Access,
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
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl SecurityRule {
    fn mark(&self) -> Option<Uuid> { self.description.as_deref()?.parse().ok().filter(|_| self.direction == Direction::Inbound) }

    fn read(&self, name: &str) -> NativeRule {
        let ranges = [
            (&self.source_address_prefix, &self.source_address_prefixes),
            (&self.source_port_range, &self.source_port_ranges),
            (&self.destination_address_prefix, &self.destination_address_prefixes),
            (&self.destination_port_range, &self.destination_port_ranges),
        ];
        let [sources, origins, destinations, ports] = ranges.map(|(one, many)| one.iter().chain(many).map(String::as_str).filter(|held| !held.is_empty()).collect_vec());
        let is_denial = self.access == Access::Deny;
        let is_whole = matches!(*origins, ["*" | "0-65535"]) && matches!(*destinations, ["*" | "VirtualNetwork"]) && (is_denial || !sources.contains(&"Internet"));
        let named = |held: &[&str]| if held.is_empty() { "application security groups".to_owned() } else { held.join(",") };
        NativeRule {
            mark: self.mark(),
            precedence: self.priority.into(),
            verdict: if is_denial { Verdict::Deny } else { Verdict::Allow },
            traffic: IngressRule::read(&self.protocol, ports.iter().copied(), sources.iter().map(|&source| if source == "Internet" { "*" } else { source }))
                .filter(|rules| is_whole && !rules.is_empty()),
            text: format!("{name}: {:?} {} {} from {} to {}", self.access, self.protocol, ports.join(","), named(&sources), named(&destinations)),
            ..
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Firewall {
    type Native = azure::Resource<VirtualNetwork>;
    type Related = ResourceIndex<SecurityGroup>;

    const ENDPOINT: ResourceType = NETWORKS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn check(_: &Subscription, wanted: &FirewallRequest<'_>) -> Result<(), ProviderError> {
        let unfiltered = wanted.ingress.iter().find(|rule| rule.protocol == Protocol::Icmp && rule.source.addr().is_ipv6());
        unfiltered.map_or(Ok(()), |rule| Err(PROVIDER.refuse(rule, Refusal::Unsupported("a network security group filters no ICMPv6"))))
    }

    fn rows<'scope>(account: &'scope Subscription, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<azure::Resource<VirtualNetwork>, ProviderError>> {
        let Some(Lookup::Owner(_)) = lookup else { return account.rows(NETWORKS, lookup) };
        Natives::<azure::Resource<SecurityGroup>>::rows(account, GROUPS, lookup).map_ok(guarded_network).boxed()
    }

    async fn related(account: &Subscription, natives: &[azure::Resource<VirtualNetwork>]) -> Result<ResourceIndex<SecurityGroup>, ProviderError> {
        let subnets = natives.iter().filter_map(|native| native.properties.as_ref()).flat_map(|network| &network.subnets).filter_map(|subnet| subnet.properties.as_ref());
        account.related(GROUPS, subnets.filter_map(|subnet| attached(subnet.network_security_group.as_ref())).collect()).await
    }

    fn observe(_: &Subscription, native: azure::Resource<VirtualNetwork>, groups: &ResourceIndex<SecurityGroup>) -> Result<Observation<Self>, ProviderError> { firewall(native, groups, None) }

    async fn find_order(account: &Subscription, wanted: &FirewallRequest<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let Some(native) = Self::fetch(account, wanted.network).await? else { return Ok(None) };
        let own = sibling_resource_id(account, GROUPS, owner)?;
        let groups = account.related(GROUPS, BTreeSet::from([own.clone()])).await?;
        groups.get(&own).map(|group| owned(group, owner)).transpose()?;
        firewall(native, &groups, Some((&own, &wanted.ingress))).map(Some)
    }

    async fn apply(account: &Subscription, _: &Observation<Self>, wanted: &FirewallRequest<'_>, attempt: Uuid) -> Result<Operation, ProviderError> {
        let owner = wanted.owner;
        let id = sibling_resource_id(account, GROUPS, owner)?;
        let Some(native) = Natives::<azure::Resource<SecurityGroup>>::fetch(account, GROUPS, &id).await? else {
            let body = json!({ "properties": { "securityRules": security_rules(wanted, owner, Vec::new())? } });
            return account.place(GROUPS, &id, Some(owner), attempt, body).await.map(Operation::from);
        };
        owned(&native, owner)?;
        let (_, group) = native.into_parts()?;
        if permitted(inbound(Some(owner), &wanted.ingress, &group.security_rules).0, wanted)?.matches(wanted) {
            let is_attached = |subnet: &&str| group.subnets.iter().filter_map(|link| link.id.as_deref()).any(|id| id.eq_ignore_ascii_case(subnet));
            return match wanted.subnets.values().copied().find(|subnet| !is_attached(subnet)) {
                Some(subnet) => attach(account, |held| &mut held.network_security_group, subnet, &id, true, attempt).await,
                None => Ok(Operation::default()),
            };
        }
        let change = |native: &mut azure::Resource<SecurityGroup>| {
            owned(native, owner)?;
            let rules = &mut native.properties.get_or_insert_default().security_rules;
            *rules = security_rules(wanted, owner, mem::take(rules))?;
            Ok(())
        };
        account.edit(GROUPS, &id, attempt, change).await
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Operation, ProviderError> {
        let owner = PROVIDER.owner(found)?;
        let id = sibling_resource_id(account, GROUPS, owner)?;
        let Some(group) = Natives::<azure::Resource<SecurityGroup>>::fetch(account, GROUPS, &id).await? else { return Ok(Operation::default()) };
        owned(&group, owner)?;
        match group.properties.as_ref().and_then(|held| attached(held.subnets.first())) {
            Some(subnet) => attach(account, |held| &mut held.network_security_group, &subnet, &id, false, attempt).await,
            None => account.discard(GROUPS, &id, group.etag.as_deref(), attempt).await,
        }
    }
}

fn guarded_network(group: azure::Resource<SecurityGroup>) -> azure::Resource<VirtualNetwork> {
    let guarded = NativeSubnet { network_security_group: group.id.as_deref().map(reference), ..NativeSubnet::default() };
    let subnet = azure::Resource { provisioning: group.provisioning.clone(), properties: Some(guarded), ..azure::Resource::<NativeSubnet>::default() };
    azure::Resource { properties: Some(VirtualNetwork { subnets: vec![subnet], ..VirtualNetwork::default() }), ..group }
}

fn firewall(native: azure::Resource<VirtualNetwork>, groups: &ResourceIndex<SecurityGroup>, order: Option<(&str, &BTreeSet<IngressRule>)>) -> Result<Observation<Firewall>, ProviderError> {
    let (native, network) = native.into_parts()?;
    let subnets = network.subnets.iter().filter_map(|subnet| subnet.properties.as_ref().map(|held| (attached(held.network_security_group.as_ref()), held.prefixes(), subnet.condition())));
    let subnets = subnets.collect_vec();
    let is_owned = |guard: &&str| groups.get(guard).is_some_and(|group| group.owner().is_some());
    let own = order.map_or_else(|| subnets.iter().filter_map(|(guard, ..)| guard.as_deref()).find(is_owned), |(own, _)| Some(own));
    let group = own.and_then(|own| groups.get(own));
    let owner = group.and_then(azure::Resource::owner);
    let rules = |guard: Option<&str>| {
        let mark = owner.as_ref().and_then(Owner::request).filter(|_| guard == own);
        guard.and_then(|guard| groups.properties(guard)).map_or_default(|group| inbound(mark, order.map_or(const { &BTreeSet::new() }, |(_, desired)| desired), &group.security_rules).0)
    };
    let open = if order.is_some() { rules(own) } else { Firewall::across(subnets.iter().map(|(guard, ..)| rules(guard.as_deref()))) };
    let (covered, others): (Vec<_>, Vec<_>) = subnets.iter().partition(|(guard, ..)| guard.as_deref() == own);
    let covered = covered.into_iter().filter(|_| group.is_some()).collect_vec();
    let guards = others.into_iter().flat_map(|(guard, prefixes, _)| guard.iter().flat_map(move |guard| prefixes.iter().map(move |range| (*range, guard.clone())))).collect();
    let firewall = Firewall { subnets: Some(covered.iter().flat_map(|(_, prefixes, _)| prefixes).copied().collect()), guards, ..open };
    let is_changing = covered.iter().any(|(.., condition)| matches!(condition, Condition::Pending | Condition::Leaving));
    let condition = if is_changing { Condition::Pending } else { group.map_or(Condition::Ready, azure::Resource::condition) };
    Ok(Observation { owner, condition, ..observed(native, network.resource_guid, firewall)? })
}

// --- [SECURITY_RULES]

fn inbound(owner: Option<Uuid>, wanted: &BTreeSet<IngressRule>, natives: &[azure::Resource<SecurityRule>]) -> (Firewall, BTreeMap<String, u16>) {
    let rules = natives.iter().filter_map(|native| native.name.as_deref().zip(native.properties.as_ref())).filter(|(_, rule)| rule.direction == Direction::Inbound);
    let mut priorities = rules.clone().map(|(name, rule)| (name.to_ascii_lowercase(), rule.priority)).collect::<BTreeMap<_, _>>();
    let taken = priorities.values().copied().collect::<BTreeSet<_>>();
    let mut free = (100..=4096).filter(move |priority| !taken.contains(priority));
    let precedence = |rule: &IngressRule| {
        let priority = match priorities.entry(part_name(owner?, rule)) {
            Entry::Occupied(held) => *held.get(),
            Entry::Vacant(slot) => *slot.insert(free.next()?),
        };
        Some(i32::from(priority))
    };
    let observed = Firewall::read(owner, rules.map(|(name, rule)| rule.read(name)), wanted, precedence);
    (observed, priorities)
}

fn permitted(observed: Firewall, wanted: &FirewallRequest<'_>) -> Result<Firewall, ProviderError> {
    observed.obstacle(wanted).map_or(Ok(observed), |reason| Err(PROVIDER.refuse(reason, Refusal::State("another owner closes what it opens"))))
}

fn security_rules(wanted: &FirewallRequest<'_>, owner: Uuid, held: Vec<azure::Resource<SecurityRule>>) -> Result<Vec<azure::Resource<SecurityRule>>, ProviderError> {
    let (observed, priorities) = inbound(Some(owner), &wanted.ingress, &held);
    let managed = permitted(observed, wanted)?.managed(wanted);
    let stated = wanted.ingress.intersection(&managed).map(|rule| (part_name(owner, rule), rule)).collect::<BTreeMap<_, _>>();
    let is_stated = |native: &azure::Resource<SecurityRule>| native.name.as_ref().is_some_and(|name| stated.contains_key(&name.to_ascii_lowercase()));
    let is_ours = |native: &azure::Resource<SecurityRule>| native.properties.as_ref().is_some_and(|rule| rule.mark() == Some(owner));
    let rival = held.iter().find(|native| is_stated(native) && !is_ours(native)).and_then(|native| native.name.as_deref());
    rival.map_or(Ok(()), |name| Err(PROVIDER.refuse(name, Refusal::Foreign)))?;
    let written = stated.iter().map(|(name, rule)| {
        let priority = *priorities.get(name).ok_or_else(|| PROVIDER.refuse(name, Refusal::State("the network security group has no free priority")))?;
        let ((protocol, ports), any) = (rule.protocol.wire(), || Some("*".to_owned()));
        let properties = SecurityRule {
            description: Some(owner.to_string()),
            protocol: protocol.unwrap_or("*").to_owned(),
            priority,
            source_address_prefix: Some(rule.source.to_string()),
            source_port_range: any(),
            destination_address_prefix: any(),
            destination_port_range: ports.map(|ports| ports.to_string()).or_else(any),
            ..SecurityRule::default()
        };
        Ok(azure::Resource { name: Some(name.clone()), properties: Some(properties), ..azure::Resource::<SecurityRule>::default() })
    });
    let written = written.collect::<Result<Vec<_>, ProviderError>>()?;
    Ok(held.into_iter().filter(|native| !(is_stated(native) || wanted.closes && is_ours(native))).chain(written).collect())
}
