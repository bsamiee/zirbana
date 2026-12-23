use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::Path;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::Privilege;
use zirbana_ssh::file::WriteOptions;

use crate::errors::MachineError;
use crate::probe;

// --- [INTERFACES] ----------------------------------------------------------------------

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

    pub async fn observe(connection: &Connection) -> Result<Vec<Self>, MachineError> {
        let reply = connection.exec(["ip", "-json", "-details", "address", "show", "up"], &[], Privilege::Login).await?;
        probe::json(connection, "Linux network interfaces", &reply)
    }
}

// --- [ROUTING] -------------------------------------------------------------------------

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
    pub async fn to(connection: &Connection, destination: IpAddr) -> Result<Self, MachineError> {
        let target = destination.to_string();
        let reply = connection.exec(["ip", "-json", "route", "get", &target], &[], Privilege::Login).await?;
        let [route]: [Self; 1] = probe::json(connection, &format!("kernel route to {target}"), &reply)?;
        Ok(route)
    }
}

// --- [KERNEL_SETTINGS] -----------------------------------------------------------------

#[must_use]
pub const fn forwarding_key(prefix: IpNet) -> &'static str {
    match prefix {
        IpNet::V4(_) => "net.ipv4.ip_forward",
        IpNet::V6(_) => "net.ipv6.conf.all.forwarding",
    }
}

pub async fn sysctl_matches(connection: &Connection, settings: &BTreeMap<&str, String>) -> Result<bool, MachineError> {
    const READ: &str = r#"
        export PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
        for key; do
            value=$(sysctl -n "$key") || exit $?
            printf '%s\0' "$value"
        done
    "#;
    if settings.is_empty() {
        return Ok(true);
    }
    settings
        .keys()
        .try_for_each(|key| valid_key(key).ok_or_else(|| MachineError::unavailable(connection, format!("read kernel setting `{key}`"))))?;
    let reply = connection.exec(["sh", "-c", READ, "sh"].into_iter().chain(settings.keys().copied()), &[], Privilege::Login).await?;
    match reply.as_slice() {
        [output @ .., 0] => {
            let decoded = str::from_utf8(output).map_err(|source| MachineError::decoding(connection, "kernel settings", source))?;
            Ok(decoded.split('\0').eq_by(settings.values(), |actual, expected| actual.split_ascii_whitespace().eq(expected.split_ascii_whitespace())))
        }
        _ => Err(MachineError::reading(connection, "kernel settings")),
    }
}

pub async fn reconcile_sysctl(connection: &Connection, owner: &str, settings: &BTreeMap<&str, String>) -> Result<bool, MachineError> {
    const APPLY: &str = r#"PATH="/usr/sbin:/sbin${PATH:+:$PATH}" exec sysctl -w "$@""#;
    (!owner.is_empty() && !owner.starts_with('.') && owner.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')))
        .ok_or_else(|| MachineError::unavailable(connection, format!("use `{owner}` as a sysctl profile name")))?;
    let file = format!("/etc/sysctl.d/{owner}.conf");
    let body = settings
        .iter()
        .map(|(key, value)| {
            (valid_key(key) && !value.contains(['\0', '\r', '\n', '#', ';']))
                .then(|| format!("{key} = {value}\n"))
                .ok_or_else(|| MachineError::unavailable(connection, format!("encode kernel setting `{key}`")))
        })
        .collect::<Result<String, _>>()?;
    let stored = connection.read_file(Path::new(&file), Privilege::Root).await?;
    match (stored.as_deref(), body.is_empty()) {
        (None, true) => Ok(false),
        (Some(_), true) => {
            connection.exec(["rm", "-f", "--", &file], &[], Privilege::Root).await?;
            Ok(true)
        }
        (native, false) => match (native == Some(body.as_bytes()), sysctl_matches(connection, settings).await?) {
            (true, true) => Ok(false),
            (persisted, active) => {
                if !active {
                    let assignments = settings.iter().map(|(key, value)| format!("{key}={value}"));
                    let applied = connection.run(["sh", "-c", APPLY, "sh"].into_iter().map(str::to_owned).chain(assignments), &[], Privilege::Root).await;
                    match sysctl_matches(connection, settings).await {
                        Ok(true) => (),
                        result => {
                            applied?.require_success(connection.host(), || format!("apply kernel settings in `{file}`"))?;
                            result?.ok_or_else(|| MachineError::unavailable(connection, format!("observe requested kernel settings from `{file}`")))?;
                        }
                    }
                }
                if !persisted {
                    connection.write_file(Path::new(&file), body.as_bytes(), WriteOptions { privilege: Privilege::Root, ..WriteOptions::default() }).await?;
                }
                Ok(true)
            }
        },
    }
}

fn valid_key(key: &str) -> bool {
    !key.starts_with('-')
        && key.split(['.', '/']).all(|segment| !segment.is_empty() && segment != "..")
        && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/'))
}
