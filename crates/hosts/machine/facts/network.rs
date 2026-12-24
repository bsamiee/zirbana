use core::net::IpAddr;
use core::num::NonZero;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};

use crate::commands::Privilege;
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interface {
    #[serde(rename(deserialize = "ifindex"))]
    pub index: NonZero<u32>,
    #[serde(rename(deserialize = "ifname"))]
    pub name: String,
    pub mtu: Option<NonZero<u32>>,
    #[serde(default, rename(deserialize = "operstate"))]
    pub state: LinkState,
    #[serde(default, rename(deserialize = "addr_info"))]
    pub addresses: Vec<Address>,
    #[serde(rename(deserialize = "linkinfo"), skip_serializing_if = "Option::is_none")]
    pub link: Option<Link>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    #[serde(rename(deserialize = "info_kind"), skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LinkState {
    Up,
    Down,
    #[serde(rename = "LOWERLAYERDOWN")]
    LowerLayerDown,
    Dormant,
    Testing,
    #[serde(rename = "NOTPRESENT")]
    NotPresent,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Global,
    Site,
    Link,
    Host,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "AddressReading", rename_all = "camelCase")]
pub struct Address {
    pub network: IpNet,
    pub scope: Option<Scope>,
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub temporary: bool,
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub deprecated: bool,
    #[serde(flatten)]
    pub duplicate_detection: DuplicateDetection,
}

#[derive(Deserialize)]
struct AddressReading {
    local: IpAddr,
    prefixlen: u8,
    scope: Option<Scope>,
    #[serde(default)]
    temporary: bool,
    #[serde(default)]
    deprecated: bool,
    #[serde(flatten)]
    duplicate_detection: DuplicateDetection,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DuplicateDetection {
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub tentative: bool,
    #[serde(default, rename(deserialize = "dadfailed", serialize = "dadFailed"), skip_serializing_if = "core::ops::Not::not")]
    pub failed: bool,
}

impl TryFrom<AddressReading> for Address {
    type Error = ipnet::PrefixLenError;

    fn try_from(address: AddressReading) -> Result<Self, Self::Error> {
        let AddressReading { local, prefixlen, scope, temporary, deprecated, duplicate_detection } = address;
        Ok(Self { network: IpNet::new(local, prefixlen)?, scope, temporary, deprecated, duplicate_detection })
    }
}

impl Interface {
    pub fn routable_addresses(&self) -> impl Iterator<Item = IpAddr> {
        self.addresses.iter().filter_map(|address| {
            let local = address.network.addr();
            let unusable = match local {
                IpAddr::V4(ip) => ip.is_link_local() || ip.is_broadcast() || matches!(ip.octets(), [0, ..]),
                IpAddr::V6(ip) => ip.is_unicast_link_local(),
            };
            (matches!(self.state, LinkState::Up | LinkState::Unknown)
                && matches!(address.scope, Some(Scope::Global | Scope::Site))
                && !(address.temporary
                    || address.deprecated
                    || address.duplicate_detection.tentative
                    || address.duplicate_detection.failed
                    || unusable
                    || local.is_loopback()
                    || local.is_unspecified()
                    || local.is_multicast()))
            .then_some(local)
        })
    }

    pub async fn observe(machine: &Machine) -> Result<Vec<Self>, MachineError> {
        #[derive(Deserialize)]
        struct Device {
            flags: Vec<String>,
            #[serde(flatten)]
            interface: Interface,
        }

        let reply = machine.exec(["ip", "-json", "-details", "address", "show"], &[], Privilege::User).await?;
        let devices: Vec<Device> = machine.decode("Linux network interfaces", &reply)?;
        Ok(devices.into_iter().filter(|device| device.flags.iter().any(|flag| flag == "UP")).map(|device| device.interface).collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    #[serde(rename(deserialize = "dst"))]
    pub destination: IpAddr,
    pub gateway: Option<IpAddr>,
    #[serde(rename(deserialize = "dev"))]
    pub interface: String,
    #[serde(rename(deserialize = "prefsrc"), alias = "src")]
    pub source: Option<IpAddr>,
}

impl Route {
    pub async fn to(machine: &Machine, destination: IpAddr) -> Result<Self, MachineError> {
        let target = destination.to_string();
        let reply = machine.exec(["ip", "-json", "route", "get", &target], &[], Privilege::User).await?;
        let [route]: [Self; 1] = machine.decode(&format!("kernel route to {target}"), &reply)?;
        Ok(route)
    }
}
