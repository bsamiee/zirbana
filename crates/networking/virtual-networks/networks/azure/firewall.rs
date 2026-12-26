use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use futures::future::join_all;
use ipnet::IpNet;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, ResourceType, Subscription, failure, is_pending};
use zirbana_accounts::{Kind, Natives, Observation, Operation, Owner, ProviderError, Refusal, azure};

use super::{NETWORKS, NativeSubnet, PROVIDER, VirtualNetwork, attached, observed, owner_of, rewrite, sibling_resource_id, update_subnet_attachment};
use crate::networks::part_name;
use crate::resources::{Firewall, FirewallRequest, IngressRule, NativeRule, Protocol};

// --- [VALUES] --------------------------------------------------------------------------

const GROUPS: ResourceType = ResourceType { name: "networkSecurityGroups", ..NETWORKS };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecurityGroup {
    provisioning_state: Option<PollerStatus>,
    #[serde(default)]
    security_rules: Vec<azure::Resource<SecurityRule>>,
    #[serde(default)]
    subnets: Vec<Reference>,
}

impl SecurityGroup {
    fn read(&self, owner: Option<Uuid>, wanted: &BTreeSet<IngressRule>) -> Firewall {
        let rules = self.security_rules.iter().filter_map(|native| native.name.as_deref().zip(native.properties.as_ref()));
        let held = rules.clone().map(|(name, rule)| (name, rule.priority)).collect::<BTreeMap<_, _>>();
        let planned = owner.into_iter().flat_map(|owner| rule_priorities(owner, wanted, &held)).filter_map(|(_, rule, priority)| Some((*rule, priority?.into())));
        let inbound = rules.filter(|(_, rule)| rule.direction.eq_ignore_ascii_case("Inbound"));
        Firewall::new(owner, None, inbound.map(|(name, rule)| rule.read(name)), planned)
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

    fn read(&self, name: &str) -> NativeRule {
        let ranges = [
            (&self.source_address_prefix, &self.source_address_prefixes),
            (&self.source_port_range, &self.source_port_ranges),
            (&self.destination_address_prefix, &self.destination_address_prefixes),
            (&self.destination_port_range, &self.destination_port_ranges),
        ];
        let [sources, origins, destinations, ports] = ranges.map(|(one, many)| one.iter().chain(many).map(String::as_str).filter(|held| !held.is_empty()).collect_vec());
        let is_whole = matches!(*origins, ["*" | "0-65535"]) && matches!(*destinations, ["*" | "VirtualNetwork"]);
        let named = |held: &[&str]| if held.is_empty() { "application security groups".to_owned() } else { held.join(",") };
        NativeRule {
            mark: self.mark(),
            precedence: self.priority.into(),
            denies: !self.access.eq_ignore_ascii_case("Allow"),
            traffic: IngressRule::read(&self.protocol, ports.iter().copied(), sources.iter().copied()).filter(|rules| is_whole && !rules.is_empty()),
            text: format!("{name}: {} {} {} from {} to {}", self.access, self.protocol, ports.join(","), named(&sources), named(&destinations)),
            ..
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Firewall {
    type Native = azure::Resource<Value>;

    const ENDPOINT: ResourceType = NETWORKS;
    const MARKS: bool = false;

    async fn observe(account: &Subscription, native: azure::Resource<Value>) -> Result<Observation<Self>, ProviderError> { firewall(account, native, None).await }

    async fn recover(account: &Subscription, wanted: &FirewallRequest<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let Some(native) = account.fetch(NETWORKS, wanted.network).await? else { return Ok(None) };
        firewall(account, native, Some((sibling_resource_id(account, GROUPS, owner)?, wanted))).await.map(Some)
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &FirewallRequest<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owner = PROVIDER.owner(found)?;
        let (held, group) = (&found.observed, sibling_resource_id(account, GROUPS, owner)?);
        if account.fetch(GROUPS, &group).await?.is_none() {
            let body = account.tracked(owner, json!({ "properties": { "securityRules": security_rules(wanted, owner, Vec::new())? } }))?;
            return account.place(GROUPS, &group, attempt, body).await.map(|placed| placed.operation);
        }
        let is_ruled = held.opens(wanted).is_empty() && held.closes(wanted).is_empty();
        match wanted.subnets.iter().find(|(range, _)| is_ruled && !held.covers([*range])) {
            Some((_, subnet)) => update_subnet_attachment(account, GROUPS, subnet, (None, Some(&group)), attempt).await,
            None => account.edit(GROUPS, &group, attempt, |native| rewrite(native, "securityRules", |rows| security_rules(wanted, owner, rows))).await,
        }
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = sibling_resource_id(account, GROUPS, PROVIDER.owner(found)?)?;
        let Some(group) = account.client.resource::<SecurityGroup>(&account.url(GROUPS, &id)?).await? else { return Ok(None) };
        match group.properties.and_then(|held| attached(held.subnets.first())) {
            Some(subnet) => update_subnet_attachment(account, GROUPS, &subnet, (Some(&id), None), attempt).await,
            None => account.discard(GROUPS, &id, group.etag.as_deref(), attempt).await,
        }
    }
}

async fn firewall(account: &Subscription, native: azure::Resource<Value>, asked: Option<(String, &FirewallRequest<'_>)>) -> Result<Observation<Firewall>, ProviderError> {
    let guarded = |subnet: azure::Resource<Value>| subnet.decode::<NativeSubnet>().map(|held| (attached(held.network_security_group.as_ref()), held));
    let subnets = native.decode::<VirtualNetwork>()?.subnets.into_iter().map(guarded).collect::<Result<Vec<_>, _>>()?;
    let guards = || subnets.iter().filter_map(|(guard, _)| guard.as_ref());
    let (asked, wanted) = asked.unzip();
    let stated = wanted.map_or(const { &BTreeSet::new() }, |wanted| &wanted.ingress);
    let own = asked.or_else(|| guards().find(|guard| owner_of(guard).is_some()).cloned());
    let owner = own.as_deref().and_then(owner_of).and_then(|owner| owner.request());
    let groups = join_all(guards().chain(&own).unique().map(async |id| {
        let found = account.client.resource::<SecurityGroup>(&account.url(GROUPS, id)?).await?;
        Ok(found.and_then(|found| found.properties).map(|group| (id.clone(), (group.read(owner, stated), group.provisioning_state))))
    }));
    let groups = groups.await.into_iter().filter_map(Result::transpose).collect::<Result<BTreeMap<_, _>, ProviderError>>()?;
    let group = own.as_ref().and_then(|id| groups.get(id));
    let covered = subnets.iter().filter(|(guard, _)| group.is_some() && *guard == own).map(|(_, subnet)| subnet).collect_vec();
    let open = subnets.iter().map(|(guard, _)| guard.as_ref().and_then(|id| groups.get(id)).map_or_default(|(held, _)| held.unmanaged.clone()));
    let unmanaged = open.reduce(|left, right| &left & &right).unwrap_or_default();
    let undecoded = groups.values().flat_map(|(held, _)| {
        let partial = held.unmanaged.difference(&unmanaged).map(|rule| format!("{rule} in some of the subnets"));
        held.undecoded.iter().cloned().chain(partial)
    });
    let undecoded = undecoded.collect();
    let firewall = Firewall { subnets: Some(covered.iter().flat_map(|subnet| subnet.prefixes()).collect()), unmanaged, undecoded, ..group.map_or_default(|(held, _)| held.clone()) };
    let ready = group.is_none_or(|(_, state)| *state == Some(PollerStatus::Succeeded)) && !covered.iter().any(|subnet| subnet.provisioning_state.as_ref().is_some_and(is_pending));
    let foreign = |range: &IpNet| {
        let (guard, _) = subnets.iter().find(|(_, subnet)| subnet.prefixes().contains(range))?;
        guard.as_ref().filter(|_| *guard != own).map(|guard| format!("{guard} stands in front of {range}"))
    };
    let obstacle = wanted.and_then(|wanted| wanted.subnets.keys().find_map(foreign)).or_else(|| firewall.obstacle(stated));
    let failure = group.and_then(|(_, state)| failure(state.as_ref())).or(obstacle);
    Ok(Observation { owner: owner.filter(|_| group.is_some()).map(Owner::Request), ready, failure, ..observed(native, firewall)? })
}

fn rule_priorities<'rule>(owner: Uuid, wanted: &'rule BTreeSet<IngressRule>, held: &BTreeMap<&str, u16>) -> impl Iterator<Item = (String, &'rule IngressRule, Option<u16>)> {
    let mut free = (100..=4096).filter(move |priority| held.values().all(|taken| taken != priority));
    wanted.iter().map(move |rule| {
        let name = part_name(owner, rule);
        let priority = held.get(name.as_str()).copied().or_else(|| free.next());
        (name, rule, priority)
    })
}

fn security_rules(wanted: &FirewallRequest<'_>, owner: Uuid, held: Vec<azure::Resource<Value>>) -> Result<Vec<Value>, ProviderError> {
    let held = held.into_iter().map(|native| Ok((native.decode::<SecurityRule>()?, native))).collect::<Result<Vec<_>, ProviderError>>()?;
    let taken = held.iter().filter_map(|(rule, native)| Some((native.name.as_deref()?, rule.priority))).collect::<BTreeMap<_, _>>();
    let stated = rule_priorities(owner, &wanted.ingress, &taken).collect_vec();
    let is_kept = |(rule, native): &&(SecurityRule, azure::Resource<Value>)| (!wanted.closes || rule.mark() != Some(owner)) && stated.iter().all(|(name, ..)| native.name.as_ref() != Some(name));
    let kept = held.iter().filter(is_kept).map(|(_, native)| Ok(json!(native)));
    let written = stated.iter().map(|(name, rule, priority)| {
        let priority = priority.ok_or_else(|| PROVIDER.refuse(name, Refusal::State("the network security group has no free priority")))?;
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
    kept.chain(written).collect()
}
