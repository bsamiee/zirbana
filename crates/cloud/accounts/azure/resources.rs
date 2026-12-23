use std::collections::BTreeMap;

use azure_core::http::Url;
use serde::Deserialize;

use super::ENDPOINT;
use crate::errors::ProviderError;
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

pub const COMPUTE_API: &str = "2026-04-01";
pub const DISK_API: &str = "2026-03-02";
pub const NETWORK_API: &str = "2026-03-01";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENVELOPES]

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resource<P> {
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub location: Option<String>,
    pub etag: Option<String>,
    pub tags: Option<BTreeMap<String, String>>,
    pub properties: Option<P>,
    pub sku: Option<Sku>,
    #[serde(default)]
    pub zones: Vec<String>,
    pub managed_by: Option<String>,
    #[serde(default)]
    pub managed_by_extended: Vec<String>,
}

impl<P> Resource<P> {
    pub fn tag(&self, tag: &str) -> Option<&str> { self.tags.as_ref()?.iter().find_map(|(key, value)| key.eq_ignore_ascii_case(tag).then_some(value.as_str())) }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Reference {
    pub id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Sku {
    pub name: Option<String>,
    pub tier: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    pub value: Vec<T>,
    pub next_link: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub enum Revision<'revision> {
    New,
    Match(&'revision str),
}

// --- [NETWORK_INTERFACES]

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkInterface {
    #[serde(rename = "enableIPForwarding")]
    pub enable_ip_forwarding: Option<bool>,
    pub virtual_machine: Option<Reference>,
    #[serde(default)]
    pub ip_configurations: Vec<Resource<InterfaceAddress>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterfaceAddress {
    pub subnet: Option<Reference>,
    pub primary: Option<bool>,
    #[serde(rename = "publicIPAddress")]
    pub public_ip_address: Option<Reference>,
    #[serde(rename = "privateIPAddress")]
    pub private_ip_address: Option<String>,
    #[serde(rename = "privateIPAddressVersion")]
    pub private_ip_address_version: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn resource_url(subscription: &str, segments: &[&str], version: &str) -> Result<Url, ProviderError> {
    let valid = |segment: &str| !matches!(segment, "" | "." | "..");
    (valid(subscription) && !subscription.contains(['/', '\\', '?', '#']) && segments.iter().copied().all(valid))
        .then_some(())
        .ok_or_else(|| ProviderError::sdk(Provider::Azure, "form resource path")("invalid Azure resource path segment"))?;
    let mut url = Url::parse(ENDPOINT).map_err(ProviderError::sdk(Provider::Azure, "address Azure Resource Manager"))?;
    url.path_segments_mut()
        .map_err(|()| ProviderError::sdk(Provider::Azure, "form resource path")("expected an Azure resource URL"))?
        .pop_if_empty()
        .extend(["subscriptions", subscription])
        .extend(segments);
    url.query_pairs_mut().append_pair("api-version", version);
    Ok(url)
}

pub fn identified_url(subscription: &str, identifier: &str, namespace: &str, kind: &str, version: &str) -> Result<Url, ProviderError> {
    let parts = identifier.split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        ["", subscriptions, actual_subscription, groups, group, providers, actual_namespace, actual_kind, name]
            if subscriptions.eq_ignore_ascii_case("subscriptions")
                && groups.eq_ignore_ascii_case("resourceGroups")
                && providers.eq_ignore_ascii_case("providers")
                && actual_subscription.eq_ignore_ascii_case(subscription)
                && actual_namespace.eq_ignore_ascii_case(namespace)
                && actual_kind.eq_ignore_ascii_case(kind)
                && !matches!(*group, "" | "." | "..")
                && !matches!(*name, "" | "." | "..") =>
            resource_url(actual_subscription, &[groups, group, providers, actual_namespace, actual_kind, name], version),
        _ => Err(ProviderError::sdk(Provider::Azure, "resolve the ARM resource ID")(format!("{identifier} does not identify a {namespace}/{kind} resource in subscription {subscription}"))),
    }
}
