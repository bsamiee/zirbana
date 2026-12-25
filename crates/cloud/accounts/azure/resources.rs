use std::collections::BTreeMap;

use azure_core::http::Url;
use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::ENDPOINT;
use crate::errors::ProviderError;
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

pub const COMPUTE_API: &str = "2026-04-01";
pub const DISK_API: &str = "2026-03-02";
pub const NETWORK_API: &str = "2026-03-01";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceId<'path> {
    parent: &'path str,
    pub kind: &'path str,
    pub name: &'path str,
}

impl<'path> ResourceId<'path> {
    #[must_use]
    pub fn parse(path: &'path str) -> Option<Self> {
        let (collection, name) = path.rsplit_once('/')?;
        let (parent, kind) = collection.rsplit_once('/')?;
        (parent.starts_with('/') && [kind, name].into_iter().all(is_name)).then_some(Self { parent, kind, name })
    }

    #[must_use]
    pub fn parent(self, kind: &str, child: &str) -> Option<&'path str> { (self.kind.eq_ignore_ascii_case(child) && Self::parse(self.parent)?.kind.eq_ignore_ascii_case(kind)).then_some(self.parent) }
}

// --- [ENVELOPES]

#[derive(Debug, Clone, Deserialize, Serialize)]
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
    pub zones: Option<Vec<String>>,
    pub managed_by: Option<String>,
    pub managed_by_extended: Option<Vec<String>>,
    pub system_data: Option<SystemData>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl<P> Resource<P> {
    pub fn tag(&self, tag: &str) -> Option<&str> { self.tags.as_ref()?.iter().find_map(|(key, value)| key.eq_ignore_ascii_case(tag).then_some(value.as_str())) }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemData {
    pub created_at: Option<Timestamp>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Reference {
    pub id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Sku {
    pub name: Option<String>,
    pub tier: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page<T> {
    pub value: Vec<T>,
    pub next_link: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub enum Revision<'revision> {
    New,
    Match(&'revision str),
}

// --- [NETWORK_INTERFACES]

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkInterface {
    #[serde(rename = "enableIPForwarding")]
    pub enable_ip_forwarding: Option<bool>,
    pub virtual_machine: Option<Reference>,
    #[serde(default)]
    pub ip_configurations: Vec<Resource<InterfaceAddress>>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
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
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn resource_url(subscription: &str, segments: &[&str], version: &str) -> Result<Url, ProviderError> {
    (is_name(subscription) && !subscription.contains(['/', '\\', '?', '#']) && segments.iter().copied().all(is_name))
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
    let expected = [Some(""), Some("subscriptions"), Some(subscription), Some("resourceGroups"), None, Some("providers"), Some(namespace)];
    let expected = expected.into_iter().chain(kind.split('/').flat_map(|kind| [Some(kind), None]));
    let is_alike = identifier.split('/').zip_longest(expected).all(|pair| matches!(pair, EitherOrBoth::Both(part, name) if name.map_or_else(|| is_name(part), |name| part.eq_ignore_ascii_case(name))));
    let invalid = || ProviderError::sdk(Provider::Azure, "resolve the ARM resource ID")(format!("{identifier} does not identify a {namespace}/{kind} resource in subscription {subscription}"));
    is_alike.ok_or_else(invalid)?;
    let mut url = Url::parse(ENDPOINT).map_err(ProviderError::sdk(Provider::Azure, "address Azure Resource Manager"))?;
    url.set_path(identifier);
    url.query_pairs_mut().append_pair("api-version", version);
    Ok(url)
}

fn is_name(segment: &str) -> bool { !matches!(segment, "" | "." | "..") }
