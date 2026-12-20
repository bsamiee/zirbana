use core::net::IpAddr;
use core::num::NonZero;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::Privilege;

use crate::error::MachineError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Interface {
    pub index: NonZero<u32>,
    pub name: String,
    pub mtu: Option<NonZero<u32>>,
    pub state: LinkState,
    #[serde(skip)]
    pub flags: Vec<String>,
    pub addresses: Vec<IpNet>,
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

#[derive(Deserialize)]
struct Link {
    ifindex: NonZero<u32>,
    ifname: String,
    mtu: Option<NonZero<u32>>,
    #[serde(default)]
    operstate: LinkState,
    #[serde(default)]
    flags: Vec<String>,
    #[serde(default)]
    addr_info: Vec<Address>,
}

#[derive(Deserialize)]
struct Address {
    local: IpAddr,
    prefixlen: u8,
    #[serde(default)]
    tentative: bool,
    #[serde(default)]
    dadfailed: bool,
}

impl Interface {
    pub async fn observe(connection: &Connection) -> Result<Vec<Self>, MachineError> {
        let addresses = connection.exec(["ip", "-json", "address", "show", "up"], &[], Privilege::Login).await?;
        let links: Vec<Link> = serde_json::from_slice(&addresses).map_err(|source| MachineError::InterfaceReport { host: connection.host().to_owned(), source })?;
        links
            .into_iter()
            .map(|Link { ifindex, ifname, mtu, operstate, flags, addr_info }| {
                let addresses = addr_info
                    .into_iter()
                    .filter(|address| !address.tentative && !address.dadfailed)
                    .map(|address| {
                        IpNet::new(address.local, address.prefixlen).map_err(|source| MachineError::InterfacePrefix { host: connection.host().to_owned(), interface: ifname.clone(), source })
                    })
                    .collect::<Result<_, _>>()?;
                Ok(Self { index: ifindex, name: ifname, mtu, state: operstate, flags, addresses })
            })
            .collect()
    }
}
