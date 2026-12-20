use core::pin::pin;

use bytesize::MIB;
use futures::TryStreamExt;
use itertools::Itertools;
use serde::Deserialize;

use super::Catalog;
use crate::account::Provider;
use crate::azure::{Page, ResourceManager, resource};
use crate::error::VendorsError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Location {
    status: Option<String>,
    reason: Option<String>,
    restricted: Option<String>,
    #[serde(default)]
    supported_features: Vec<Feature>,
    #[serde(default)]
    supported_server_editions: Vec<Edition>,
    #[serde(default)]
    supported_server_versions: Vec<Capability>,
}

#[derive(Deserialize)]
struct Feature {
    name: String,
    status: Option<String>,
}

#[derive(Deserialize)]
struct Capability {
    name: Option<String>,
    status: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Edition {
    name: Option<String>,
    status: Option<String>,
    #[serde(default)]
    supported_server_skus: Vec<Sku>,
    #[serde(default)]
    supported_storage_editions: Vec<Capability>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sku {
    name: Option<String>,
    status: Option<String>,
    v_cores: Option<u32>,
    #[serde(rename = "supportedMemoryPerVcoreMb")]
    supported_memory_per_vcore_mb: Option<u64>,
    #[serde(default)]
    supported_zones: Vec<String>,
    #[serde(default)]
    supported_ha_mode: Vec<String>,
}

impl Location {
    fn restriction(&self, region: &str) -> Option<String> {
        let mut restrictions = self.supported_features.iter().filter(|feature| matches!(feature.name.as_str(), "Restricted" | "OfferRestricted")).map(|feature| feature.status.as_deref()).peekable();
        let legacy = restrictions.peek().is_none().then_some(self.restricted.as_deref());
        match restrictions.chain(legacy).min_by_key(|status| match status {
            Some("Enabled") => 0,
            Some("Disabled") => 2,
            _ => 1,
        }) {
            Some(Some("Enabled")) => Some(self.reason.clone().unwrap_or_else(|| format!("Subscription restricted in {region}"))),
            Some(Some("Disabled")) => None,
            _ => Some(format!("No confirmed subscription restriction status for {region}")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(subscription: &str, region: &str, tier: &str, size: &str, manager: &ResourceManager) -> Result<Catalog, VendorsError> {
    let path = ["providers", "Microsoft.DBforPostgreSQL", "locations", region, "capabilities"];
    let url = resource(subscription, &path, "2026-10-01")?;
    let mut pages = pin!(manager.list(url, |page: &mut Page<Location>| page.next_link.take()));
    let mut locations = Vec::new();
    let incomplete = loop {
        match pages.try_next().await {
            Ok(Some(page)) => locations.extend(page.value),
            Ok(None) => break None,
            Err(error) => break Some(error),
        }
    };
    let accepts = |status: Option<&str>| matches!(status, None | Some("Available" | "Default"));
    let editions = locations.iter().filter(|location| accepts(location.status.as_deref())).flat_map(|location| {
        location
            .supported_server_editions
            .iter()
            .filter(|edition| accepts(edition.status.as_deref()) && edition.name.as_ref().is_some_and(|name| name.eq_ignore_ascii_case(tier)))
            .map(move |edition| (location, edition))
    });
    let mut selected = editions
        .flat_map(|(location, edition)| {
            edition
                .supported_server_skus
                .iter()
                .filter(|sku| accepts(sku.status.as_deref()) && sku.name.as_ref().is_some_and(|name| name.eq_ignore_ascii_case(size)))
                .map(move |sku| (location, edition, sku))
        })
        .peekable();
    if selected.peek().is_none() {
        return Err(incomplete.unwrap_or_else(|| VendorsError::MissingOffering { provider: Provider::Azure, sku: format!("PostgreSQL {tier}/{size}"), location: format!("{subscription}/{region}") }));
    }
    let rows = selected.collect::<Vec<_>>();
    let versions = rows.iter().flat_map(|(location, _, _)| &location.supported_server_versions).filter(|row| accepts(row.status.as_deref())).filter_map(|row| row.name.clone()).collect();
    let storage = rows.iter().flat_map(|(_, edition, _)| &edition.supported_storage_editions).filter(|row| accepts(row.status.as_deref())).filter_map(|row| row.name.clone()).collect();
    let zones = rows.iter().flat_map(|(_, _, sku)| sku.supported_zones.iter().cloned()).collect();
    let hardware = rows
        .iter()
        .map(|(_, _, sku)| {
            let cpu = sku.v_cores.filter(|&cores| cores > 0);
            let memory = cpu.and_then(|cores| sku.supported_memory_per_vcore_mb?.checked_mul(MIB)?.checked_mul(u64::from(cores))).filter(|&bytes| bytes > 0);
            (cpu, memory)
        })
        .all_equal_value()
        .ok();
    let high_availability = rows
        .iter()
        .map(|(_, _, sku)| (!sku.supported_ha_mode.is_empty()).then(|| sku.supported_ha_mode.iter().any(|mode| matches!(mode.as_str(), "SameZone" | "ZoneRedundant"))))
        .all_equal_value()
        .ok()
        .flatten();
    let (vcpus, memory_bytes) = hardware.unwrap_or_default();
    let unresolved = rows
        .iter()
        .filter_map(|(location, _, _)| location.restriction(region))
        .chain(incomplete.map(|error| error.to_string()))
        .chain(hardware.is_none().then(|| format!("Azure reports conflicting hardware for {size}")))
        .unique()
        .collect();
    Ok(Catalog { versions, zones, storage, high_availability, memory_bytes, vcpus, unresolved, ..Catalog::default() })
}

pub(super) async fn instance(spec: &zirbana_document::provider::azure::FlexibleServer, id: &str, manager: &ResourceManager) -> Result<Option<super::Instance>, VendorsError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Server {
        fully_qualified_domain_name: Option<String>,
        version: Option<String>,
        state: Option<String>,
        availability_zone: Option<String>,
        replication_role: Option<String>,
        network: Option<Network>,
        high_availability: Option<Availability>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Network {
        public_network_access: Option<String>,
    }

    #[derive(Deserialize)]
    struct Availability {
        mode: Option<String>,
    }

    let endpoint = crate::azure::arm(&spec.subscription, id, "Microsoft.DBforPostgreSQL", "flexibleServers", "2026-10-01")?;
    let Some(found) = manager.find::<crate::azure::Resource<Server>>(&endpoint).await? else { return Ok(None) };
    let provider = Provider::Azure;
    let region = found.location.filter(|actual| actual.eq_ignore_ascii_case(&spec.region)).ok_or_else(|| super::mismatch(provider, id, &spec.region))?;
    let resource = found.id.filter(|actual| actual.eq_ignore_ascii_case(id)).ok_or_else(|| super::mismatch(provider, id, &spec.region))?;
    let properties = found.properties.ok_or_else(|| super::mismatch(provider, id, &spec.region))?;
    let availability = properties.high_availability.as_ref().and_then(|availability| match availability.mode.as_deref() {
        Some("SameZone" | "ZoneRedundant") => Some(true),
        Some("Disabled") => Some(false),
        _ => None,
    });
    let private = properties.network.as_ref().and_then(|network| match network.public_network_access.as_deref() {
        Some("Disabled") => Some(true),
        Some("Enabled") => Some(false),
        _ => None,
    });
    let role = match properties.replication_role.as_deref() {
        Some("Primary" | "None") => super::Role::Primary,
        Some("AsyncReplica" | "GeoAsyncReplica" | "Replica") => super::Role::Replica,
        _ => super::Role::Unknown,
    };
    let endpoints = properties.fully_qualified_domain_name.map(|host| super::Endpoint { host, port: 5432, private }).into_iter().collect();
    Ok(Some(super::Instance {
        provider,
        resource,
        immutable: None,
        version: properties.version,
        size: found.sku.and_then(|sku| sku.name),
        region,
        zone: properties.availability_zone,
        state: properties.state,
        role,
        high_availability: availability,
        endpoints,
        connector: None,
    }))
}
