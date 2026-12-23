use std::collections::BTreeSet;

use azure_core::http::Url;
use azure_core::http::poller::PollerStatus;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_API, Resource, Revision, resource_url};
use zirbana_accounts::{Provider, ProviderError};

use super::{IngressRule, InternetAccess};
use crate::networks::azure::{Networks, is_ready, missing, refused, submit};
use crate::networks::{Network, NetworkSpec, prefix_name};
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
    direction: String,
    access: String,
    protocol: String,
    source_address_prefix: Option<String>,
    destination_port_range: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    pub(super) async fn internet_access(&self, network: &Network, _: &NetworkSpec, owner: &str) -> Result<InternetAccess, ProviderError> {
        let Some(group) = self.security_group(&self.security_group_url(owner)?, owner).await? else { return Ok(InternetAccess::default()) };
        let ingress = ingress(&group, owner)?;
        let ready = ingress.is_some() && self.subnets(network).await?.iter().all(is_secured);
        Ok(InternetAccess { ready, ingress: ingress.unwrap_or_default(), unmanaged: BTreeSet::new() })
    }

    pub(super) async fn enable_internet_access(&self, network: &Network, _: &NetworkSpec, ingress: &BTreeSet<IngressRule>, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let url = self.security_group_url(owner)?;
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
                if let Some(operation) = submit(&self.client, &url, Some(&body), revision, request).await? {
                    return Ok(Some(operation));
                }
                self.security_group(&url, owner).await?.and_then(|group| group.id)
            }
        }
        .ok_or_else(|| missing(owner))?;
        for mut subnet in self.subnets(network).await?.into_iter().filter(|subnet| !is_secured(subnet)) {
            let found = Resource::<Value>::deserialize(&subnet).map_err(ProviderError::sdk(Provider::Azure, "decode the subnet"))?;
            let id = found.id.as_deref().ok_or_else(|| missing(&network.id))?;
            subnet.get_mut("properties").and_then(Value::as_object_mut).ok_or_else(|| missing(id))?.insert("networkSecurityGroup".to_owned(), json!({ "id": group }));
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

    async fn subnets(&self, network: &Network) -> Result<Vec<Value>, ProviderError> {
        let found = self.client.get::<Resource<Subnets>>(self.url(&network.id, None)?).await?;
        found.properties.map(|properties| properties.subnets).ok_or_else(|| missing(&network.id))
    }
}

fn is_secured(subnet: &Value) -> bool { subnet.pointer("/properties/networkSecurityGroup").is_some_and(|group| !group.is_null()) }

fn ingress(group: &Resource<SecurityGroup>, owner: &str) -> Result<Option<BTreeSet<IngressRule>>, ProviderError> {
    let properties = group.properties.as_ref().ok_or_else(|| missing(owner))?;
    let rules = properties.security_rules.iter().map(|rule| rule.properties.as_ref().and_then(admitted)).collect();
    Ok(is_ready(owner, properties.provisioning_state.as_ref())?.then_some(rules).flatten())
}

fn admitted(native: &SecurityRule) -> Option<IngressRule> {
    let admits = native.direction.eq_ignore_ascii_case("Inbound") && native.access.eq_ignore_ascii_case("Allow");
    let source = native.source_address_prefix.as_deref().filter(|_| admits)?.parse().ok()?;
    Some(IngressRule { protocol: native.protocol.parse().ok()?, port: native.destination_port_range.as_deref()?.parse().ok()?, source })
}
