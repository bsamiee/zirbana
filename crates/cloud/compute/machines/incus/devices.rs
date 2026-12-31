use core::{fmt, iter};
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::incus::PROVIDER;
use zirbana_accounts::{Owner, ProviderError, Refusal};

use super::Launch;
use crate::machines::Request;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Properties(BTreeMap<String, String>);

impl Properties {
    pub(crate) fn owner(&self) -> Option<Owner> { Owner::among(self.0.iter().filter_map(|(key, value)| Some((key.strip_prefix("user.")?, value)))) }

    pub(crate) fn text(&self, name: &str) -> Option<&str> { self.0.get(name).map(String::as_str).filter(|value| !value.is_empty()) }

    pub(crate) fn is_on(&self, name: &str) -> bool { self.text(name).is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on")) }

    pub(crate) fn owned(self, owner: Uuid) -> Self { self.with([(format!("user.{}", Owner::KEY).as_str(), owner)]) }

    pub(crate) fn with<'key>(self, entries: impl IntoIterator<Item = (&'key str, impl ToString)>) -> Self {
        Self(iter::chain(self.0, entries.into_iter().map(|(key, value)| (key.to_owned(), value.to_string()))).collect())
    }

    pub(crate) fn without(self, name: &str) -> Self { Self(self.0.into_iter().filter(|(key, _)| key != name).collect()) }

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

    pub(crate) fn device(self) -> Properties { Properties::default().with([("type", "disk"), ("pool", self.pool), ("source", self.name)]) }
}

impl fmt::Display for Volume<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}/{}", self.pool, self.name) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn launched(inherited: &BTreeMap<String, Properties>, pool: Option<&str>, request: &Request<'_>, owner: Uuid) -> Result<BTreeMap<String, Properties>, ProviderError> {
    let is_seeded = inherited.values().any(|device| device.text("source") == Some("cloud-init:config"));
    let seed = (!is_seeded).then(|| (Owner::name("cloud-init", owner), Properties::default().with([("type", "disk"), ("source", "cloud-init:config")])));
    let devices = [Some(root(inherited, pool, request, owner)?), card(inherited, request, owner)?, seed];
    Ok(devices.into_iter().flatten().filter(|(label, device)| inherited.get(label) != Some(device)).collect())
}

fn root(inherited: &BTreeMap<String, Properties>, pool: Option<&str>, request: &Request<'_>, owner: Uuid) -> Result<(String, Properties), ProviderError> {
    let present = inherited.iter().find(|(_, device)| device.is_root()).map(|(label, device)| (label.clone(), device.clone()));
    let (label, root) = present.unwrap_or_else(|| (Owner::name("root", owner), Properties::default().with([("type", "disk"), ("path", "/")])));
    let ordered = [("pool", pool.map(str::to_owned)), ("size", request.order.boot.bytes.map(|bytes| format!("{bytes}B")))];
    let root = root.with(ordered.into_iter().filter_map(|(key, value)| Some((key, value?))));
    root.text("pool").ok_or_else(|| PROVIDER.refuse("the root disk", "no profile names its storage pool. Select one"))?;
    Ok((label, root))
}

fn card(inherited: &BTreeMap<String, Properties>, request: &Request<'_>, owner: Uuid) -> Result<Option<(String, Properties)>, ProviderError> {
    const FILTERED: Refusal = Refusal::State("its profile filters the addresses of the network device, which stops forwarding. Launch it with another profile");
    let Launch { network, ip_forwarding, .. } = request.launch::<Launch>(PROVIDER)?;
    let cards = inherited.iter().filter(|(_, device)| device.is_card()).collect::<Vec<_>>();
    let joined = cards.iter().filter(|(_, card)| network.is_none() || card.text("network") == network.as_deref()).collect::<Vec<_>>();
    let is_filtered = joined.iter().any(|(_, card)| card.is_on("security.ipv4_filtering") || card.is_on("security.ipv6_filtering"));
    (!(is_filtered && *ip_forwarding)).ok_or_else(|| PROVIDER.refuse(request.name, FILTERED))?;
    let Some(network) = network.as_deref().filter(|_| joined.is_empty()) else { return Ok(None) };
    let replaced = cards.iter().at_most_one().map_err(|_| PROVIDER.refuse(network, "the profiles hold more than one network device and none joins it"))?;
    let label = replaced.map_or_else(|| Owner::name("network", owner), |(label, _)| (*label).clone());
    Ok(Some((label, Properties::default().with([("type", "nic"), ("network", network)]))))
}
