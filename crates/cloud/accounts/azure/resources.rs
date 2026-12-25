use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::ResourceType;

// --- [VALUES] --------------------------------------------------------------------------

pub const COMPUTE_API: &str = "2026-04-01";
pub const DISK_API: &str = "2026-03-02";
pub const NETWORK_API: &str = "2026-03-01";

pub const VIRTUAL_MACHINES: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "virtualMachines", version: COMPUTE_API };
pub const NETWORK_INTERFACES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "networkInterfaces", version: NETWORK_API };
pub const PUBLIC_ADDRESSES: ResourceType = ResourceType { name: "publicIPAddresses", ..NETWORK_INTERFACES };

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
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl<P> Resource<P> {
    pub fn tag(&self, tag: &str) -> Option<&str> { self.tags.as_ref()?.iter().find_map(|(key, value)| key.eq_ignore_ascii_case(tag).then_some(value.as_str())) }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Reference {
    pub id: Option<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkProfile {
    pub network_interfaces: Vec<Resource<InterfaceSettings>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterfaceSettings {
    pub primary: Option<bool>,
    pub delete_option: Option<DeleteOption>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum DeleteOption {
    Delete,
    #[serde(other)]
    Detach,
}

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

pub(super) fn is_name(segment: &str) -> bool { !matches!(segment, "" | "." | "..") }
