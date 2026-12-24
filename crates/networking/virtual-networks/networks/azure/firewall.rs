use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use azure_core::http::poller::PollerStatus;
use futures::future::join_all;
use ipnet::IpNet;
use itertools::{Either, Itertools, iproduct};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, Resource as Native, Revision};
use zirbana_accounts::{Observation, Operation, Owner, ProviderError, Refusal};

use super::{NativeSubnet, Networks, PROVIDER, Request, missing, observed, parts, rule_name};
use crate::resources::{Firewall, IngressRule, Ports, Protocol, Resource};

// --- [VALUES] --------------------------------------------------------------------------

const EVERYWHERE: [&str; 2] = ["0.0.0.0/0", "::/0"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SecurityGroup {
    provisioning_state: Option<PollerStatus>,
    resource_guid: Option<String>,
    #[serde(default)]
    security_rules: Vec<Native<SecurityRule>>,
    #[serde(default)]
    pub subnets: Vec<Reference>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecurityRule {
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    pub(super) async fn firewall(&self, request: &Request<'_>, id: &str) -> Result<Option<Observation<Resource>>, ProviderError> {
        let Some(network) = self.find::<super::VirtualNetwork>(request.network_id()).await? else { return Ok(None) };
        let attached = network.properties.iter().flat_map(|network| &network.subnets).map(attachment).collect_vec();
        let others = attached.iter().flatten().filter(|held| *held != id).unique().map(|held| self.find::<SecurityGroup>(held));
        let others = join_all(others).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
        let is_attached = attached.iter().all(|held| held.as_deref() == Some(id));
        let own = self.find::<SecurityGroup>(id).await?;
        let absent = || Ok(Observation::new(id, id, Some(Owner::Request(request.owner)), false, firewall(&[], Some(request.owner), &others).into()));
        let found = own.map_or_else(absent, |native| group(&native, Some(request.owner), &others))?;
        Ok(Some(Observation { ready: found.ready && is_attached, ..found }))
    }

    pub(super) async fn put_firewall(
        &self,
        request: &Request<'_>,
        id: &str,
        subnets: &BTreeMap<IpNet, &str>,
        found: Option<&Observation<Resource>>,
        attempt: Uuid,
    ) -> Result<Option<Operation>, ProviderError> {
        if found.is_none_or(|found| found.revision.is_none()) {
            let body = json!({ "location": self.0.region()?, "tags": { (Owner::KEY): request.owner }, "properties": { "securityRules": [] } });
            let operation = self.submit(id, Some(&body), Revision::New, attempt).await?;
            if operation.is_some() {
                return Ok(operation);
            }
        }
        for subnet in subnets.values() {
            let native = self.find::<NativeSubnet>(subnet).await?.ok_or_else(|| missing(subnet))?;
            match attachment(&native) {
                Some(held) if held == id => {}
                Some(_) => return Err(PROVIDER.refuse(subnet, Refusal::State("the subnet has another network security group"))),
                None => {
                    let operation = self.edit(subnet, "networkSecurityGroup", json!({ "id": id }), attempt).await?;
                    if operation.is_some() {
                        return Ok(operation);
                    }
                }
            }
        }
        Ok(None)
    }

    pub(super) async fn open(&self, owner: Uuid, group: &str, rule: IngressRule, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let found = self.find::<SecurityGroup>(group).await?.and_then(|group| group.properties).ok_or_else(|| missing(group))?;
        let taken = found.security_rules.iter().filter_map(|held| Some(held.properties.as_ref()?.priority)).collect::<BTreeSet<_>>();
        let priority = (100..=4096).find(|priority| !taken.contains(priority)).ok_or_else(|| PROVIDER.refuse(group, Refusal::State("the network security group has no free priority")))?;
        let IngressRule { protocol, ports, source } = rule;
        let ports = if ports == Ports::ALL { "*".to_owned() } else { format!("{}-{}", ports.first, ports.last) };
        let protocol = if protocol == Protocol::Any { "*".to_owned() } else { format!("{protocol:?}") };
        let body = json!({ "properties": {
            "priority": priority, "direction": "Inbound", "access": "Allow", "protocol": protocol,
            "sourceAddressPrefix": source, "sourcePortRange": "*", "destinationAddressPrefix": "*", "destinationPortRange": ports
        } });
        self.submit(&format!("{group}/securityrules/{}", rule_name(owner, rule)), Some(&body), Revision::New, attempt).await
    }
}

pub(super) fn group(native: &Native<SecurityGroup>, asked: Option<Uuid>, others: &[Native<SecurityGroup>]) -> Result<Observation<Resource>, ProviderError> {
    let (id, properties) = parts(native)?;
    let found = observed(native, &id, properties.resource_guid.as_deref(), properties.provisioning_state.as_ref(), Firewall::default().into())?;
    let owner = match &found.owner {
        Some(Owner::Request(owner)) => Some(*owner).filter(|owner| asked.is_none_or(|asked| asked == *owner)),
        _ => None,
    };
    Ok(found.map(|_| firewall(&properties.security_rules, owner, others).into()))
}

fn firewall(own: &[Native<SecurityRule>], owner: Option<Uuid>, others: &[Native<SecurityGroup>]) -> Firewall {
    let foreign = others.iter().filter_map(|other| other.properties.as_ref()).flat_map(|other| &other.security_rules).map(|native| (native, None));
    let inbound = own.iter().map(|native| (native, owner)).chain(foreign).filter_map(|(native, holder)| {
        let held = native.properties.as_ref().filter(|held| held.direction.eq_ignore_ascii_case("Inbound"))?;
        let is_own = move |rule: &IngressRule| holder.is_some_and(|holder| native.name.as_deref() == Some(&rule_name(holder, rule)));
        Some(held.read().map(|decoded| decoded.into_iter().map(move |rule| (is_own(&rule), rule))))
    });
    let (decoded, undecoded): (Vec<_>, _) = inbound.partition_result();
    let (ingress, unmanaged) = decoded.into_iter().flatten().partition_map(|(is_own, rule)| if is_own { Either::Left(rule) } else { Either::Right(rule) });
    Firewall { network: None, ingress, unmanaged, undecoded }
}

fn attachment(subnet: &Native<NativeSubnet>) -> Option<String> { subnet.properties.as_ref()?.network_security_group.as_ref()?.id.as_deref().map(str::to_ascii_lowercase) }

fn address(source: &str) -> Option<IpNet> { source.parse().ok().or_else(|| source.parse::<IpAddr>().ok().map(IpNet::from)) }
