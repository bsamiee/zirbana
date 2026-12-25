use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use futures::future::join_all;
use ipnet::IpNet;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, Resource as Native, ResourceType, Revision, Subscription, failure, is_pending};
use zirbana_accounts::{Kind, Natives, Observation, Operation, Owner, ProviderError, Refusal, Submission};

use super::{NETWORKS, NativeSubnet, PROVIDER, VirtualNetwork, attached, observed, owner_of, refer, rewrite, sibling};
use crate::networks::{named, part_name};
use crate::resources::{Firewall, IngressRule, NativeRule, Perimeter, Protocol};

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
    fn read(&self, owner: Option<Uuid>, wanted: &BTreeSet<IngressRule>) -> Firewall {
        let rules = self.security_rules.iter().filter_map(|native| native.name.as_deref().zip(native.properties.as_ref()));
        let held = rules.clone().map(|(name, rule)| (name, rule.priority)).collect::<BTreeMap<_, _>>();
        let planned = owner.into_iter().flat_map(|owner| places(owner, wanted, &held)).filter_map(|(_, rule, priority)| Some((*rule, priority?.into())));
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
    type Native = Native<Value>;

    const ENDPOINT: ResourceType = NETWORKS;
    const MARKS: bool = false;

    async fn observe(account: &Subscription, native: Native<Value>) -> Result<Observation<Self>, ProviderError> { firewall(account, native, None).await }

    async fn recover(account: &Subscription, wanted: &Perimeter<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let Some(native) = account.fetch(NETWORKS, wanted.network).await? else { return Ok(None) };
        firewall(account, native, Some((sibling(account, GROUPS, owner)?, wanted))).await.map(Some)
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
            Some((_, subnet)) => refer(account, GROUPS, subnet, (None, Some(&group)), attempt).await,
            None => account.edit(GROUPS, &group, attempt, |native| rewrite(native, "securityRules", |rows| governed(wanted, owner, rows))).await,
        }
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(&found.identity.id, "removing it needs an owner"))?;
        let url = account.url(GROUPS, &named(owner))?;
        let Some(group) = account.client.resource::<SecurityGroup>(&url).await? else { return Ok(None) };
        match group.properties.and_then(|held| attached(held.subnets.first())) {
            Some(subnet) => refer(account, GROUPS, &subnet, (Some(url.path()), None), attempt).await,
            None => account.client.change(Method::Delete, &url, group.etag.as_deref().map(Revision::Match), attempt, None::<&Value>).await,
        }
    }
}

async fn firewall(account: &Subscription, native: Native<Value>, asked: Option<(String, &Perimeter<'_>)>) -> Result<Observation<Firewall>, ProviderError> {
    let subnets = native.decode::<VirtualNetwork>()?.subnets;
    let subnets = subnets.iter().map(|subnet| subnet.decode::<NativeSubnet>().map(|held| (attached(held.network_security_group.as_ref()), held)));
    let subnets = subnets.collect::<Result<Vec<_>, _>>()?;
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
    let behind = covered.iter().flat_map(|subnet| subnet.prefixes()).collect();
    let firewall = Firewall { subnets: Some(behind), unmanaged, undecoded, ..group.map_or_default(|(held, _)| held.clone()) };
    let ready = group.is_none_or(|(_, state)| *state == Some(PollerStatus::Succeeded)) && !covered.iter().any(|subnet| subnet.provisioning_state.as_ref().is_some_and(is_pending));
    let guarded = |range: &IpNet| {
        let (guard, _) = subnets.iter().find(|(_, subnet)| subnet.prefixes().contains(range))?;
        guard.as_ref().filter(|_| *guard != own).map(|guard| format!("{guard} stands in front of {range}"))
    };
    let obstacle = wanted.and_then(|wanted| wanted.subnets.keys().find_map(guarded)).or_else(|| firewall.obstacle(stated));
    let failure = group.and_then(|(_, state)| failure(state.as_ref())).or(obstacle);
    Ok(Observation { owner: owner.filter(|_| group.is_some()).map(Owner::Request), ready, failure, ..observed(native, firewall)? })
}

fn places<'rule>(owner: Uuid, wanted: &'rule BTreeSet<IngressRule>, held: &BTreeMap<&str, u16>) -> impl Iterator<Item = (String, &'rule IngressRule, Option<u16>)> {
    let mut free = (100..=4096).filter(move |priority| held.values().all(|taken| taken != priority));
    wanted.iter().map(move |rule| {
        let name = part_name(owner, rule);
        let priority = held.get(name.as_str()).copied().or_else(|| free.next());
        (name, rule, priority)
    })
}

fn governed(wanted: &Perimeter<'_>, owner: Uuid, held: Vec<Native<Value>>) -> Result<Vec<Value>, ProviderError> {
    let held = held.into_iter().map(|native| Ok((native.decode::<SecurityRule>()?, native))).collect::<Result<Vec<_>, ProviderError>>()?;
    let taken = held.iter().filter_map(|(rule, native)| Some((native.name.as_deref()?, rule.priority))).collect::<BTreeMap<_, _>>();
    let stated = places(owner, &wanted.ingress, &taken).collect_vec();
    let is_kept = |(rule, native): &&(SecurityRule, Native<Value>)| (!wanted.closes || rule.mark() != Some(owner)) && stated.iter().all(|(name, ..)| native.name.as_ref() != Some(name));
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
