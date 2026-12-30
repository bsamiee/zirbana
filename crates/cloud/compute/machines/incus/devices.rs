use core::{fmt, iter};
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Owner, ProviderError, Refusal};

use super::PROVIDER;
use crate::machines::Request;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Properties(BTreeMap<String, String>);

impl Properties {
    pub(crate) fn mark(owner: Uuid) -> (String, String) { (format!("user.{}", Owner::KEY), owner.to_string()) }

    pub(crate) fn owner(&self) -> Option<Owner> { Owner::among(self.0.iter().filter_map(|(key, value)| Some((key.strip_prefix("user.")?, value)))) }

    pub(crate) fn text(&self, name: &str) -> Option<&str> { self.0.get(name).map(String::as_str).filter(|value| !value.is_empty()) }

    pub(crate) fn is_on(&self, name: &str) -> bool { self.text(name).is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on")) }

    pub(crate) fn with(self, entries: impl IntoIterator<Item = (String, String)>) -> Self { Self(iter::chain(self.0, entries).collect()) }

    pub(crate) fn without(self, name: &str) -> Self { Self(self.0.into_iter().filter(|(key, _)| key != name).collect()) }

    fn device<'value>(entries: impl IntoIterator<Item = (&'value str, &'value str)>) -> Self { Self(entries.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect()) }

    pub(crate) fn is_disk(&self) -> bool { self.text("type") == Some("disk") }

    pub(crate) fn is_card(&self) -> bool { self.text("type") == Some("nic") }

    pub(crate) fn is_root(&self) -> bool { self.is_disk() && self.text("path") == Some("/") }

    pub(crate) fn volume(&self) -> Option<Volume<'_>> {
        let is_custom = self.is_disk() && !self.is_root();
        self.text("pool").zip(self.text("source")).filter(|_| is_custom).map(|(pool, source)| Volume { pool, name: source.split_once('/').map_or(source, |(name, _)| name) })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Volume<'id> {
    pub(crate) pool: &'id str,
    pub(crate) name: &'id str,
}

impl<'id> Volume<'id> {
    pub(crate) fn of(id: &'id str) -> Result<Self, ProviderError> {
        id.split_once('/').map(|(pool, name)| Self { pool, name }).ok_or_else(|| PROVIDER.refuse(id, "the ID of a volume names its pool, then the volume"))
    }

    pub(crate) fn device(self) -> Properties { Properties::device([("type", "disk"), ("pool", self.pool), ("source", self.name)]) }
}

impl fmt::Display for Volume<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}/{}", self.pool, self.name) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Devices(BTreeMap<String, Properties>);

impl Devices {
    pub(crate) fn get(&self, label: &str) -> Option<&Properties> { self.0.get(label) }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Properties)> { self.0.iter() }

    pub(super) fn with(self, label: &str, device: Properties) -> Self { Self(iter::chain(self.0, [(label.to_owned(), device)]).collect()) }

    pub(super) fn without(self, label: &str) -> Option<Self> { self.0.contains_key(label).then(|| Self(self.0.into_iter().filter(|(name, _)| name != label).collect())) }

    pub(super) fn merged(profiles: impl IntoIterator<Item = Self>) -> Self { Self(profiles.into_iter().flat_map(|devices| devices.0).collect()) }

    pub(super) fn launch(&self, pool: Option<&str>, network: Option<&str>, request: &Request<'_>, owner: Uuid) -> Result<Self, ProviderError> {
        let is_seeded = self.0.values().any(|device| device.text("source") == Some("cloud-init:config"));
        let seed = (!is_seeded).then(|| (Owner::name("cloud-init", owner), Properties::device([("type", "disk"), ("source", "cloud-init:config")])));
        let devices = [Some(self.root(pool, request, owner)?), self.card(network, request, owner)?, seed];
        Ok(Self(devices.into_iter().flatten().filter(|(label, device)| self.get(label) != Some(device)).collect()))
    }

    fn root(&self, pool: Option<&str>, request: &Request<'_>, owner: Uuid) -> Result<(String, Properties), ProviderError> {
        let inherited = self.iter().find(|(_, device)| device.is_root()).map(|(label, device)| (label.clone(), device.clone()));
        let (label, root) = inherited.unwrap_or_else(|| (Owner::name("root", owner), Properties::device([("type", "disk"), ("path", "/")])));
        let ordered = [("pool", pool.map(str::to_owned)), ("size", request.boot.bytes.map(|bytes| format!("{bytes}B")))];
        let root = root.with(ordered.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))));
        root.text("pool").ok_or_else(|| PROVIDER.refuse("the root disk", "no profile names its storage pool. Select one"))?;
        Ok((label, root))
    }

    fn card(&self, network: Option<&str>, request: &Request<'_>, owner: Uuid) -> Result<Option<(String, Properties)>, ProviderError> {
        let Some(network) = network else { return Ok(None) };
        let cards = self.iter().filter(|(_, device)| device.is_card()).collect::<Vec<_>>();
        match cards.iter().find(|(_, card)| card.text("network") == Some(network)) {
            Some((_, card)) => {
                let is_filtered = ["security.ipv4_filtering", "security.ipv6_filtering"].into_iter().any(|filter| card.is_on(filter));
                let forwards = request.network.is_some_and(|attachment| attachment.ip_forwarding);
                (!(forwards && is_filtered))
                    .ok_or_else(|| PROVIDER.refuse(request.name, Refusal::State("its profile filters the addresses of the network device, which stops forwarding. Launch it with another profile")))?;
                Ok(None)
            }
            None => {
                let replaced = cards.iter().at_most_one().map_err(|_| PROVIDER.refuse(network, "the profiles hold more than one network device and none joins it"))?;
                let label = replaced.map_or_else(|| Owner::name("network", owner), |(label, _)| (*label).clone());
                Ok(Some((label, Properties::device([("type", "nic"), ("network", network)]))))
            }
        }
    }
}
