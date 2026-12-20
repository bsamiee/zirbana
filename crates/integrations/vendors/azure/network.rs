use azure_core::http::poller::PollerStatus;
use serde::Deserialize;

use super::{Reference, Resource};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NetworkInterface {
    #[serde(rename = "enableIPForwarding")]
    pub enable_ip_forwarding: Option<bool>,
    pub virtual_machine: Option<Reference>,
    #[serde(default)]
    pub ip_configurations: Vec<Resource<IpConfiguration>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IpConfiguration {
    pub subnet: Option<Reference>,
    pub primary: Option<bool>,
    #[serde(rename = "publicIPAddress")]
    pub public_ip_address: Option<Reference>,
    #[serde(rename = "privateIPAddress")]
    pub private_ip_address: Option<String>,
    #[serde(rename = "privateIPAddressVersion")]
    pub private_ip_address_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicIp {
    pub resource_guid: Option<String>,
    pub provisioning_state: Option<PollerStatus>,
    pub ip_address: Option<String>,
    pub ip_configuration: Option<Reference>,
    pub nat_gateway: Option<Reference>,
    #[serde(rename = "publicIPAddressVersion")]
    pub version: Option<String>,
    #[serde(rename = "publicIPAllocationMethod")]
    pub method: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VirtualNetwork {
    pub provisioning_state: Option<PollerStatus>,
    pub resource_guid: Option<String>,
    pub address_space: Option<AddressSpace>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AddressSpace {
    #[serde(default)]
    pub address_prefixes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Subnet {
    pub provisioning_state: Option<PollerStatus>,
    pub address_prefix: Option<String>,
    #[serde(default)]
    pub address_prefixes: Vec<String>,
    pub route_table: Option<Reference>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RouteTable {
    pub provisioning_state: Option<PollerStatus>,
    pub resource_guid: Option<String>,
    #[serde(default)]
    pub routes: Vec<Resource<Route>>,
    #[serde(default)]
    pub subnets: Vec<Reference>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Route {
    pub address_prefix: Option<String>,
    pub next_hop_type: Option<String>,
    pub next_hop_ip_address: Option<String>,
    pub provisioning_state: Option<PollerStatus>,
}
