use std::collections::BTreeMap;

use futures::future::join_all;
use itertools::Itertools;
use serde::Deserialize;
use serde_with::{DefaultOnNull, serde_as};
use zirbana_accounts::ProviderError;

use super::{Project, refused};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Devices = BTreeMap<String, BTreeMap<String, String>>;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Project {
    pub(super) async fn launch_devices(&self, profiles: &[String], network: Option<&str>) -> Result<Devices, ProviderError> {
        #[serde_as]
        #[derive(Deserialize)]
        struct Profile {
            #[serde_as(as = "DefaultOnNull")]
            #[serde(default)]
            devices: Devices,
        }

        let loaded = join_all(profiles.iter().map(async |name| {
            let found = self.client.find::<Profile>(&["profiles", name]).await?;
            found.map(|profile| profile.value.devices).ok_or_else(|| refused(name, "the project has no such profile"))
        }));
        let held = loaded.await.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<Devices>();
        let root = match &self.pool {
            Some(pool) => assigned(&held, "root", ("type", "disk"), ("path", "/"), ("pool", pool))?,
            None => None,
        };
        let interface = match network {
            Some(network) => assigned(&held, "network", ("type", "nic"), ("type", "nic"), ("network", network))?,
            None => None,
        };
        let has_seed = held.values().any(|device| device.get("source").is_some_and(|source| source == "cloud-init:config"));
        let seed = (!has_seed).then(|| (free_label(&held, "cloud-init"), device([("type", "disk"), ("source", "cloud-init:config")])));
        Ok([root, interface, seed].into_iter().flatten().collect())
    }
}

fn assigned(held: &Devices, role: &str, kind: (&str, &str), mark: (&str, &str), wanted: (&str, &str)) -> Result<Option<(String, BTreeMap<String, String>)>, ProviderError> {
    let has = |device: &BTreeMap<String, String>, (key, value): (&str, &str)| device.get(key).is_some_and(|actual| actual == value);
    let matching = held.iter().filter(|(_, device)| has(device, kind) && has(device, mark)).collect::<Vec<_>>();
    match matching.as_slice() {
        devices if devices.iter().any(|(_, device)| has(device, wanted)) => Ok(None),
        [] => Ok(Some((free_label(held, role), device([kind, mark, wanted])))),
        [(label, found)] => {
            let kept = found.iter().filter(|(key, _)| !matches!(key.as_str(), "nictype" | "parent")).map(|(key, value)| (key.as_str(), value.as_str()));
            Ok(Some(((*label).clone(), device(kept.chain([wanted])))))
        }
        _ => Err(refused(role, "the profiles hold more than one such device and none uses the requested one")),
    }
}

fn free_label(devices: &Devices, role: &str) -> String {
    let numbered = (1..=devices.len()).map(|index| format!("{role}-{index}"));
    core::iter::once(role.to_owned()).chain(numbered).find_or_last(|label| !devices.contains_key(label)).unwrap_or_default()
}

fn device<'value>(entries: impl IntoIterator<Item = (&'value str, &'value str)>) -> BTreeMap<String, String> { entries.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

pub(crate) fn volume(pool: &str, name: &str) -> BTreeMap<String, String> { device([("type", "disk"), ("pool", pool), ("source", name)]) }

pub(crate) fn is_volume(held: &BTreeMap<String, String>, pool: &str, name: &str) -> bool { volume(pool, name).iter().all(|(key, value)| held.get(key) == Some(value)) }
