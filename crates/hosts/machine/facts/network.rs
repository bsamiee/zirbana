use core::net::{IpAddr, SocketAddr};
use core::{num::NonZero, ops::Not};

use ipnet::IpNet;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

#[cfg(any(target_os = "linux", feature = "ssh"))]
use super::linux;
#[cfg(target_os = "macos")]
use super::macos;
use crate::{commands::Privilege, errors::MachineError, machine::Machine};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Link {
    #[serde(rename(deserialize = "info_kind"), skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "UPPERCASE")]
pub enum LinkState {
    Up,
    Down,
    LowerLayerDown,
    Dormant,
    Testing,
    NotPresent,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Global,
    Site,
    Link,
    Host,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Address {
    #[serde(flatten, deserialize_with = "deserialize_prefix", serialize_with = "serialize_network")]
    #[schemars(with = "Prefix<'static>")]
    pub network: IpNet,
    pub scope: Option<Scope>,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub temporary: bool,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub deprecated: bool,
    #[serde(flatten)]
    pub duplicate_detection: DuplicateDetection,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DuplicateDetection {
    #[serde(default, skip_serializing_if = "Not::not")]
    pub tentative: bool,
    #[serde(default, rename(deserialize = "dadfailed", serialize = "dadFailed"), skip_serializing_if = "Not::not")]
    pub failed: bool,
}

impl Interface {
    pub fn routable_addresses(&self) -> impl Iterator<Item = IpAddr> {
        let addresses = self.addresses.iter().filter(|Address { scope, temporary, deprecated, duplicate_detection: DuplicateDetection { tentative, failed }, .. }| {
            matches!(self.state, LinkState::Up | LinkState::Unknown) && matches!(scope, Some(Scope::Global | Scope::Site)) && !(*temporary || *deprecated || *tentative || *failed)
        });
        addresses.map(|address| address.network.addr()).filter(|address| !(address.is_multicast() || matches!(address, IpAddr::V4(ip) if ip.is_link_local())))
    }

    pub async fn observe(machine: &Machine) -> Result<Vec<Self>, MachineError> {
        #[derive(Deserialize)]
        struct Device {
            flags: Vec<String>,
            #[serde(flatten)]
            interface: Interface,
        }
        let reply = machine.exec(["ip", "-json", "-details", "address", "show"], &[], Privilege::User).await?;
        let devices = machine.decode::<Vec<Device>>("Linux network interfaces", &reply)?.into_iter();
        Ok(devices.filter(|device| device.flags.iter().any(|flag| flag == "UP")).map(|device| device.interface).collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    #[serde(rename(deserialize = "dst"))]
    pub destination: IpAddr,
    pub gateway: Option<IpAddr>,
    #[serde(rename(deserialize = "dev"))]
    pub interface: String,
    #[serde(rename(deserialize = "prefsrc"))]
    pub source: Option<IpAddr>,
}

impl Route {
    pub async fn to(machine: &Machine, destination: IpAddr) -> Result<Self, MachineError> {
        #[derive(Deserialize)]
        struct Via {
            host: IpAddr,
        }
        #[derive(Deserialize)]
        struct Reply {
            #[serde(flatten)]
            route: Route,
            via: Option<Via>,
        }
        let target = destination.to_string();
        let reply = machine.exec(["ip", "-json", "route", "get", &target], &[], Privilege::User).await?;
        let [Reply { route, via }] = machine.decode(&format!("kernel route to {target}"), &reply)?;
        Ok(Self { gateway: route.gateway.or(via.map(|via| via.host)), ..route })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct Program {
    pub pid: u32,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Socket {
    pub address: SocketAddr,
    pub peer: Option<SocketAddr>,
    pub program: Option<Program>,
}

impl Socket {
    pub async fn observe(machine: &Machine) -> Result<Vec<Self>, MachineError> {
        let sockets = match machine {
            #[cfg(target_os = "macos")]
            Machine::Local => macos::sockets(machine).await?,
            #[cfg(any(target_os = "linux", feature = "ssh"))]
            _ => linux::sockets(machine).await?,
        };
        let canonical = |address: SocketAddr| SocketAddr::new(address.ip().to_canonical(), address.port());
        Ok(sockets.into_iter().map(|Self { address, peer, program }| Self { address: canonical(address), peer: peer.map(canonical), program }).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[derive(Serialize, JsonSchema)]
struct Prefix<'network> {
    network: &'network IpNet,
}

fn serialize_network<S: Serializer>(network: &IpNet, serializer: S) -> Result<S::Ok, S::Error> { Prefix { network }.serialize(serializer) }

fn deserialize_prefix<'de, D: Deserializer<'de>>(deserializer: D) -> Result<IpNet, D::Error> {
    #[derive(Deserialize)]
    struct AddressPrefix {
        local: IpAddr,
        prefixlen: u8,
    }
    let AddressPrefix { local, prefixlen } = AddressPrefix::deserialize(deserializer)?;
    IpNet::new(local, prefixlen).map_err(de::Error::custom)
}
