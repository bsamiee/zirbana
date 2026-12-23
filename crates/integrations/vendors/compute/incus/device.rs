use core::net::{Ipv4Addr, Ipv6Addr};
use std::collections::BTreeMap;

use futures::future::join_all;
use itertools::Itertools;
use serde::Deserialize;
use serde_with::{DefaultOnNull, serde_as};

use super::{Client, InstanceCreate};
use crate::account::Provider;
use crate::errors::{VendorsError, sdk};

#[derive(Debug, Clone, Copy)]
pub enum Device<'device> {
    Root { pool: &'device str },
    Volume { pool: &'device str, name: &'device str, path: Option<&'device str> },
    Network { network: &'device str, ipv4: Option<Ipv4Addr>, ipv6: Option<Ipv6Addr> },
}

impl Device<'_> {
    pub(super) fn config(self) -> BTreeMap<String, String> {
        match self {
            Self::Root { pool } => config([("type", "disk"), ("pool", pool), ("path", "/")]),
            Self::Volume { pool, name, path } => config([("type", "disk"), ("pool", pool), ("source", name)].into_iter().chain(path.map(|path| ("path", path)))),
            Self::Network { network, ipv4, ipv6 } => config([("type", "nic"), ("network", network)])
                .into_iter()
                .chain(ipv4.map(|address| ("ipv4.address".to_owned(), address.to_string())))
                .chain(ipv6.map(|address| ("ipv6.address".to_owned(), address.to_string())))
                .collect(),
        }
    }
}

fn config<'value>(entries: impl IntoIterator<Item = (&'value str, &'value str)>) -> BTreeMap<String, String> { entries.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

impl Client {
    pub(super) async fn launch_devices(&self, profiles: &[String], input: &InstanceCreate<'_>) -> Result<BTreeMap<String, BTreeMap<String, String>>, VendorsError> {
        #[serde_as]
        #[derive(Deserialize)]
        struct Profile {
            name: String,
            #[serde_as(as = "DefaultOnNull")]
            #[serde(default)]
            devices: BTreeMap<String, BTreeMap<String, String>>,
        }

        let mut local: BTreeMap<_, _> = input.devices.iter().map(|(label, device)| (label.clone(), device.config())).collect();
        if matches!((input.pool, input.network, input.cloud_init), (None, None, None)) {
            return Ok(local);
        }
        let loaded = join_all(profiles.iter().map(async |name| {
            self.named(&["profiles", name], name, |profile: &Profile| &profile.name)
                .await?
                .map(|(profile, _)| profile.devices)
                .ok_or_else(|| sdk(Provider::Incus, "resolve a launch profile")(format!("profile {name} was not found in this project")))
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        let effective: BTreeMap<_, _> = loaded.into_iter().flatten().chain(local.clone()).collect();
        local.extend(input.pool.map(|pool| root_device(&effective, pool)).transpose()?.flatten());
        local.extend(input.network.map(|network| network_device(&effective, network)).transpose()?.flatten());
        local.extend(
            input
                .cloud_init
                .filter(|_| !effective.values().any(|device| value(device, "type") == Some("disk") && value(device, "source") == Some("cloud-init:config")))
                .map(|_| (free_label(&effective, "cloud-init"), config([("type", "disk"), ("source", "cloud-init:config")]))),
        );
        Ok(local)
    }
}

fn root_device(devices: &BTreeMap<String, BTreeMap<String, String>>, pool: &str) -> Result<Option<(String, BTreeMap<String, String>)>, VendorsError> {
    let root = devices
        .iter()
        .filter(|(_, device)| value(device, "type") == Some("disk") && value(device, "path") == Some("/"))
        .at_most_one()
        .map_err(|_| sdk(Provider::Incus, "select the root disk")("multiple device labels define the root disk"))?;
    Ok(match root {
        Some((_, device)) if value(device, "pool") == Some(pool) => None,
        Some((label, device)) => {
            let mut device = device.clone();
            device.insert("pool".to_owned(), pool.to_owned());
            Some((label.clone(), device))
        }
        None => Some((free_label(devices, "root"), Device::Root { pool }.config())),
    })
}

fn network_device(devices: &BTreeMap<String, BTreeMap<String, String>>, network: &str) -> Result<Option<(String, BTreeMap<String, String>)>, VendorsError> {
    let mut nics = devices.iter().filter(|(_, device)| value(device, "type") == Some("nic"));
    if nics.clone().any(|(_, device)| value(device, "network") == Some(network)) {
        Ok(None)
    } else {
        Ok(Some(match (nics.next(), nics.next()) {
            (None, _) => (free_label(devices, "network"), Device::Network { network, ipv4: None, ipv6: None }.config()),
            (Some((label, device)), None) => {
                let mut device = device.clone();
                device.remove("nictype");
                device.remove("parent");
                device.insert("network".to_owned(), network.to_owned());
                (label.clone(), device)
            }
            _ => return Err(sdk(Provider::Incus, "select the network interface")("multiple interfaces exist and none uses the requested network")),
        }))
    }
}

fn free_label(devices: &BTreeMap<String, BTreeMap<String, String>>, role: &str) -> String {
    core::iter::once(role.to_owned())
        .chain((1..=devices.len()).map(|index| format!("{role}-{index}")))
        .find(|label| !devices.contains_key(label))
        .unwrap_or_else(|| format!("{role}-{}", devices.len() + 1))
}

pub(super) fn volume_device(device: &BTreeMap<String, String>, pool: &str, volume: &str) -> bool {
    value(device, "type") == Some("disk") && value(device, "pool") == Some(pool) && value(device, "source") == Some(volume) && value(device, "path") != Some("/")
}

fn value<'device>(device: &'device BTreeMap<String, String>, key: &str) -> Option<&'device str> { device.get(key).map(String::as_str) }
