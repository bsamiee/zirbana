use std::collections::BTreeSet;

use async_trait::async_trait;
use azure_core::http::Url;
use azure_core::http::poller::PollerStatus;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, Revision};
use zirbana_accounts::{Operation, ProviderError};

use super::{Networks, Subnet, canonical, is_ready, missing, refused};
use crate::internet_access::{IngressProvider, IngressRule, InternetAccess};
use crate::networks::{Network, NetworkSpec, prefix_name};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Subnets {
    #[serde(default)]
    subnets: Vec<Resource<Subnet>>,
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
    direction: String,
    access: String,
    protocol: String,
    source_address_prefix: Option<String>,
    source_port_range: Option<String>,
    destination_address_prefix: Option<String>,
    destination_port_range: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl IngressProvider for Networks {
    async fn internet_access(&self, network: &Network, _: &NetworkSpec, owner: &str) -> Result<InternetAccess, ProviderError> {
        let Some(group) = self.security_group(&self.security_group_url(owner)?, owner).await? else { return Ok(InternetAccess::default()) };
        let id = group.id.as_deref().ok_or_else(|| missing(owner))?;
        let ingress = ingress(&group, owner)?;
        let ready = ingress.is_some() && self.subnets(network).await?.iter().all(|subnet| group_of(subnet).is_some_and(|held| held.eq_ignore_ascii_case(id)));
        Ok(InternetAccess { ready, ingress: ingress.unwrap_or_default(), unmanaged: BTreeSet::new() })
    }

    async fn open(&self, network: &Network, _: &NetworkSpec, ingress: &BTreeSet<IngressRule>, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let url = self.security_group_url(owner)?;
        let expected = canonical(&url);
        let subnets = self.subnets(network).await?;
        subnets.iter().all(|subnet| group_of(subnet).is_none_or(|group| group.eq_ignore_ascii_case(&expected))).ok_or_else(|| refused(owner, "a subnet has another network security group"))?;
        let held = self.security_group(&url, owner).await?;
        let group = match &held {
            Some(group) if self::ingress(group, owner)?.as_ref() == Some(ingress) => group.id.clone(),
            _ => {
                let rules = ingress.iter().enumerate().map(|(index, IngressRule { protocol, port, source })| {
                    json!({ "name": prefix_name(&format!("{protocol}-{port}"), *source), "properties": {
                        "priority": 100 + index,
                        "direction": "Inbound",
                        "access": "Allow",
                        "protocol": format!("{protocol:?}"),
                        "sourceAddressPrefix": source,
                        "sourcePortRange": "*",
                        "destinationAddressPrefix": "*",
                        "destinationPortRange": port.to_string()
                    } })
                });
                let body = json!({ "location": self.region, "tags": { "owner": owner }, "properties": { "securityRules": rules.collect::<Vec<_>>() } });
                let revision = held.as_ref().map_or(Ok(Revision::New), |group| group.etag.as_deref().ok_or_else(|| missing(owner)).map(Revision::Match))?;
                if let Some(operation) = self.submit(&url, Some(&body), revision, request).await? {
                    return Ok(Some(operation));
                }
                self.security_group(&url, owner).await?.and_then(|group| group.id)
            }
        }
        .ok_or_else(|| missing(owner))?;
        for subnet in subnets.iter().filter(|subnet| group_of(subnet).is_none()) {
            let id = subnet.id.as_deref().ok_or_else(|| missing(&network.id))?;
            let operation = self.subnet_reference(&self.subnet_url(&network.id, id)?, "networkSecurityGroup", None, Some(&group), Uuid::new_v5(&request, id.as_bytes())).await?;
            if operation.is_some() {
                return Ok(operation);
            }
        }
        Ok(None)
    }

    async fn close(&self, network: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let url = self.security_group_url(owner)?;
        let Some(group) = self.security_group(&url, owner).await? else { return Ok(None) };
        let group_id = group.id.as_deref().ok_or_else(|| missing(owner))?;
        for subnet in self.subnets(network).await?.iter().filter(|subnet| group_of(subnet).is_some_and(|held| held.eq_ignore_ascii_case(group_id))) {
            let id = subnet.id.as_deref().ok_or_else(|| missing(&network.id))?;
            let operation = self.subnet_reference(&self.subnet_url(&network.id, id)?, "networkSecurityGroup", Some(group_id), None, Uuid::new_v5(&request, id.as_bytes())).await?;
            if operation.is_some() {
                return Ok(operation);
            }
        }
        self.submit(&url, None, Revision::Match(group.etag.as_deref().ok_or_else(|| missing(owner))?), request).await
    }
}

impl Networks {
    async fn security_group(&self, url: &Url, owner: &str) -> Result<Option<Resource<SecurityGroup>>, ProviderError> {
        let found = self.client.resource::<SecurityGroup>(url).await?;
        found.as_ref().is_none_or(|group| group.tag("owner") == Some(owner)).ok_or_else(|| refused(owner, "the network security group has another owner"))?;
        Ok(found)
    }

    fn security_group_url(&self, owner: &str) -> Result<Url, ProviderError> { self.url("networkSecurityGroups", owner, None) }

    async fn subnets(&self, network: &Network) -> Result<Vec<Resource<Subnet>>, ProviderError> {
        let found = self.client.get::<Resource<Subnets>>(self.network_url(&network.id)?).await?;
        found.properties.map(|properties| properties.subnets).ok_or_else(|| missing(&network.id))
    }
}

fn group_of(subnet: &Resource<Subnet>) -> Option<&str> { subnet.properties.as_ref()?.network_security_group.as_ref()?.id.as_deref() }

fn ingress(group: &Resource<SecurityGroup>, owner: &str) -> Result<Option<BTreeSet<IngressRule>>, ProviderError> {
    let properties = group.properties.as_ref().ok_or_else(|| missing(owner))?;
    let rules = properties.security_rules.iter().map(|rule| rule.properties.as_ref().and_then(admitted)).collect();
    Ok(is_ready(owner, properties.provisioning_state.as_ref())?.then_some(rules).flatten())
}

fn admitted(native: &SecurityRule) -> Option<IngressRule> {
    let admits = native.direction.eq_ignore_ascii_case("Inbound")
        && native.access.eq_ignore_ascii_case("Allow")
        && native.source_port_range.as_deref() == Some("*")
        && native.destination_address_prefix.as_deref() == Some("*");
    let source = native.source_address_prefix.as_deref().filter(|_| admits)?.parse().ok()?;
    Some(IngressRule { protocol: native.protocol.parse().ok()?, port: native.destination_port_range.as_deref()?.parse().ok()?, source })
}
