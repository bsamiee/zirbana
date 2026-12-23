use std::collections::{BTreeMap, BTreeSet};

use azure_core::http::Url;
use azure_core::http::poller::PollerStatus;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_API, Resource, Revision, resource_url};
use zirbana_accounts::{Provider, ProviderError};

use super::Ingress;
use crate::networks::azure::{Networks, is_ready, missing, refused, submit};
use crate::networks::{Network, NetworkSpec};
use crate::operations::Operation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Subnets {
    #[serde(default)]
    subnets: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecurityGroup {
    provisioning_state: Option<PollerStatus>,
    #[serde(default)]
    security_rules: Vec<Resource<SecurityRule>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecurityRule {
    protocol: String,
    source_address_prefix: Option<String>,
    #[serde(default)]
    source_address_prefixes: BTreeSet<String>,
    destination_port_range: Option<String>,
    #[serde(default)]
    destination_port_ranges: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    pub(super) async fn enable_internet_access(&self, network: &Network, _: &NetworkSpec, ingress: &Ingress, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let url = self.security_group_url(owner)?;
        let held = self.security_group(&url, owner).await?;
        let sources = ingress.sources.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
        let traffic = [("Tcp", &ingress.tcp_ports), ("Udp", &ingress.udp_ports)].into_iter().filter(|(_, ports)| !ports.is_empty() && !sources.is_empty());
        let desired = traffic.map(|(protocol, ports)| (protocol.to_owned(), ports.iter().map(u16::to_string).collect::<BTreeSet<_>>())).collect::<BTreeMap<_, _>>();
        let group = match &held {
            Some(group) if is_ready(owner, group.properties.as_ref().and_then(|properties| properties.provisioning_state.as_ref()))? && admits(group, &sources, &desired) => group.id.clone(),
            _ => {
                let rules = desired.iter().enumerate().map(|(index, (protocol, ports))| {
                    json!({ "name": protocol, "properties": {
                        "priority": 100 + index,
                        "direction": "Inbound",
                        "access": "Allow",
                        "protocol": protocol,
                        "sourceAddressPrefixes": sources,
                        "sourcePortRange": "*",
                        "destinationAddressPrefix": "*",
                        "destinationPortRanges": ports
                    } })
                });
                let body = json!({ "location": self.region, "tags": { "owner": owner }, "properties": { "securityRules": rules.collect::<Vec<_>>() } });
                let revision = held.as_ref().map_or(Ok(Revision::New), |group| group.etag.as_deref().ok_or_else(|| missing(owner)).map(Revision::Match))?;
                if let Some(operation) = submit(&self.client, &url, Some(&body), revision, request).await? {
                    return Ok(Some(operation));
                }
                self.security_group(&url, owner).await?.and_then(|group| group.id)
            }
        }
        .ok_or_else(|| missing(owner))?;
        let subnets = self.client.get::<Resource<Subnets>>(self.url(&network.id, None)?).await?.properties.ok_or_else(|| missing(&network.id))?.subnets;
        for mut subnet in subnets {
            let found = Resource::<Value>::deserialize(&subnet).map_err(ProviderError::sdk(Provider::Azure, "decode the subnet"))?;
            let id = found.id.as_deref().ok_or_else(|| missing(&network.id))?;
            let properties = subnet.get_mut("properties").and_then(Value::as_object_mut).ok_or_else(|| missing(id))?;
            if properties.get("networkSecurityGroup").is_some_and(|attached| !attached.is_null()) {
                continue;
            }
            properties.insert("networkSecurityGroup".to_owned(), json!({ "id": group }));
            let revision = Revision::Match(found.etag.as_deref().ok_or_else(|| missing(id))?);
            if let Some(operation) = submit(&self.client, &self.url(&network.id, Some(id))?, Some(&subnet), revision, Uuid::new_v5(&request, id.as_bytes())).await? {
                return Ok(Some(operation));
            }
        }
        Ok(None)
    }

    pub(super) async fn disable_internet_access(&self, _: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let url = self.security_group_url(owner)?;
        let Some(group) = self.security_group(&url, owner).await? else { return Ok(None) };
        submit(&self.client, &url, None, Revision::Match(group.etag.as_deref().ok_or_else(|| missing(owner))?), request).await
    }

    async fn security_group(&self, url: &Url, owner: &str) -> Result<Option<Resource<SecurityGroup>>, ProviderError> {
        let found = self.client.find::<Resource<SecurityGroup>>(url).await?;
        found.as_ref().is_none_or(|group| group.tag("owner") == Some(owner)).ok_or_else(|| refused(owner, "the network security group belongs to a different owner"))?;
        Ok(found)
    }

    fn security_group_url(&self, owner: &str) -> Result<Url, ProviderError> {
        resource_url(&self.subscription, &["resourceGroups", &self.resource_group, "providers", "Microsoft.Network", "networkSecurityGroups", owner], NETWORK_API)
    }
}

fn admits(group: &Resource<SecurityGroup>, sources: &BTreeSet<String>, desired: &BTreeMap<String, BTreeSet<String>>) -> bool {
    let rules = group.properties.iter().flat_map(|group| &group.security_rules).filter_map(|rule| rule.properties.as_ref());
    let held = rules.map(|rule| {
        let admitted = rule.source_address_prefix.iter().chain(&rule.source_address_prefixes).collect::<BTreeSet<_>>();
        let ports = rule.destination_port_range.iter().chain(&rule.destination_port_ranges).cloned().collect::<BTreeSet<_>>();
        (admitted.into_iter().eq(sources), (rule.protocol.clone(), ports))
    });
    let (matching, held): (Vec<_>, BTreeMap<_, _>) = held.unzip();
    matching.iter().all(|matches| *matches) && held == *desired
}
