use std::collections::BTreeMap;

use futures::future::join_all;
use itertools::Itertools;
use serde::Deserialize;
use serde_with::{DefaultOnNull, serde_as};
use zirbana_accounts::incus::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::Launch;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Device<'device> {
    Root { pool: &'device str },
    Volume { pool: &'device str, name: &'device str },
    Network { network: &'device str },
}

impl Device<'_> {
    pub(crate) fn config(self) -> BTreeMap<String, String> {
        match self {
            Self::Root { pool } => config([("type", "disk"), ("pool", pool), ("path", "/")]),
            Self::Volume { pool, name } => config([("type", "disk"), ("pool", pool), ("source", name)]),
            Self::Network { network } => config([("type", "nic"), ("network", network)]),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn launch_devices(client: &Client, profiles: &[String], launch: &Launch) -> Result<BTreeMap<String, BTreeMap<String, String>>, ProviderError> {
    #[serde_as]
    #[derive(Deserialize)]
    struct Profile {
        name: String,
        #[serde_as(as = "DefaultOnNull")]
        #[serde(default)]
        devices: BTreeMap<String, BTreeMap<String, String>>,
    }

    let loaded = join_all(profiles.iter().map(async |name| {
        client
            .find_named(&["profiles", name], name, |profile: &Profile| &profile.name)
            .await?
            .map(|(profile, _)| profile.devices)
            .ok_or_else(|| ProviderError::sdk(Provider::Incus, "resolve a launch profile")(format!("profile {name} was not found in this project")))
    }))
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    let effective: BTreeMap<_, _> = loaded.into_iter().flatten().collect();
    let root = launch.pool.as_deref().map(|pool| root_device(&effective, pool)).transpose()?.flatten();
    let network = launch.network.as_deref().map(|network| network_device(&effective, network)).transpose()?.flatten();
    let is_config = |device: &BTreeMap<String, String>| value(device, "type") == Some("disk") && value(device, "source") == Some("cloud-init:config");
    let cloud_init = (!effective.values().any(is_config)).then(|| (free_label(&effective, "cloud-init"), config([("type", "disk"), ("source", "cloud-init:config")])));
    Ok([root, network, cloud_init].into_iter().flatten().collect())
}

fn root_device(devices: &BTreeMap<String, BTreeMap<String, String>>, pool: &str) -> Result<Option<(String, BTreeMap<String, String>)>, ProviderError> {
    let root = devices
        .iter()
        .filter(|(_, device)| value(device, "type") == Some("disk") && value(device, "path") == Some("/"))
        .at_most_one()
        .map_err(|_| ProviderError::sdk(Provider::Incus, "select the root disk")("multiple device labels define the root disk"))?;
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

fn network_device(devices: &BTreeMap<String, BTreeMap<String, String>>, network: &str) -> Result<Option<(String, BTreeMap<String, String>)>, ProviderError> {
    let mut nics = devices.iter().filter(|(_, device)| value(device, "type") == Some("nic"));
    if nics.clone().any(|(_, device)| value(device, "network") == Some(network)) {
        Ok(None)
    } else {
        Ok(Some(match (nics.next(), nics.next()) {
            (None, _) => (free_label(devices, "network"), Device::Network { network }.config()),
            (Some((label, device)), None) => {
                let mut device = device.clone();
                device.remove("nictype");
                device.remove("parent");
                device.insert("network".to_owned(), network.to_owned());
                (label.clone(), device)
            }
            _ => return Err(ProviderError::sdk(Provider::Incus, "select the network interface")("multiple interfaces exist and none uses the requested network")),
        }))
    }
}

fn free_label(devices: &BTreeMap<String, BTreeMap<String, String>>, role: &str) -> String {
    core::iter::once(role.to_owned())
        .chain((1..=devices.len()).map(|index| format!("{role}-{index}")))
        .find(|label| !devices.contains_key(label))
        .unwrap_or_else(|| format!("{role}-{}", devices.len() + 1))
}

pub(crate) fn is_volume(device: &BTreeMap<String, String>, pool: &str, volume: &str) -> bool {
    value(device, "type") == Some("disk") && value(device, "pool") == Some(pool) && value(device, "source") == Some(volume) && value(device, "path") != Some("/")
}

fn config<'value>(entries: impl IntoIterator<Item = (&'value str, &'value str)>) -> BTreeMap<String, String> { entries.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

fn value<'device>(device: &'device BTreeMap<String, String>, key: &str) -> Option<&'device str> { device.get(key).map(String::as_str) }
