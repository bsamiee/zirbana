use core::pin::pin;

use azure_mgmt_postgresql::package_flexibleserver_2024_08_01::models::capability_base::Status;
use azure_mgmt_postgresql::package_flexibleserver_2024_08_01::models::flexible_server_capability::Restricted;
use azure_mgmt_postgresql::package_flexibleserver_2024_08_01::models::{CapabilityBase, FlexibleServerCapability};
use bytesize::MIB;
use futures::TryStreamExt;
use itertools::Itertools;
use serde::Deserialize;

use super::Catalog;
use crate::azure::{ResourceManager, resource};
use crate::account::Provider;
use crate::error::VendorsError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Capabilities {
    value: Vec<Location>,
    next_link: Option<String>,
}

#[derive(Deserialize)]
struct Location {
    #[serde(flatten)]
    server: FlexibleServerCapability,
    #[serde(rename = "supportedFeatures", default)]
    features: Vec<Feature>,
}

#[derive(Deserialize)]
struct Feature {
    name: String,
    status: Restricted,
}

impl Location {
    fn restriction(&self, region: &str) -> Option<String> {
        let mut restrictions = self.features.iter().filter(|feature| matches!(feature.name.as_str(), "Restricted" | "OfferRestricted")).map(|feature| &feature.status).peekable();
        let legacy = restrictions.peek().is_none().then_some(self.server.restricted.as_ref()).flatten();
        match restrictions.chain(legacy).min_by_key(|status| match status {
            Restricted::Enabled => 0,
            Restricted::UnknownValue(_) => 1,
            Restricted::Disabled => 2,
        }) {
            Some(Restricted::Enabled) => Some(self.server.capability_base.reason.clone().unwrap_or_else(|| format!("Subscription restricted in {region}"))),
            Some(Restricted::Disabled) => None,
            Some(Restricted::UnknownValue(_)) | None => Some(format!("No confirmed subscription restriction status for {region}")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read(subscription: &str, region: &str, tier: &str, size: &str, manager: &ResourceManager) -> Result<Catalog, VendorsError> {
    let path = ["providers", "Microsoft.DBforPostgreSQL", "locations", region, "capabilities"];
    let url = resource(subscription, &path, "2026-10-01")?;
    let mut pages = pin!(manager.list(url, |page: &mut Capabilities| page.next_link.take()));
    let mut locations = Vec::new();
    let incomplete = loop {
        match pages.try_next().await {
            Ok(Some(page)) => locations.extend(page.value),
            Ok(None) => break None,
            Err(error) => break Some(error),
        }
    };
    let accepts = |base: &CapabilityBase| matches!(base.status, None | Some(Status::Available | Status::Default));
    let editions = locations.iter().filter(|location| accepts(&location.server.capability_base)).flat_map(|location| {
        location
            .server
            .supported_server_editions
            .iter()
            .filter(|edition| accepts(&edition.capability_base) && edition.name.as_ref().is_some_and(|name| name.eq_ignore_ascii_case(tier)))
            .map(move |edition| (location, edition))
    });
    let mut selected = editions
        .flat_map(|(location, edition)| {
            edition
                .supported_server_skus
                .iter()
                .filter(|sku| accepts(&sku.capability_base) && sku.name.as_ref().is_some_and(|name| name.eq_ignore_ascii_case(size)))
                .map(move |sku| (location, edition, sku))
        })
        .peekable();
    if selected.peek().is_none() {
        return Err(incomplete.unwrap_or_else(|| VendorsError::MissingOffering {
            provider: Provider::Azure,
            sku: format!("PostgreSQL {tier}/{size}"),
            location: format!("{subscription}/{region}"),
        }));
    }
    let rows = selected.collect::<Vec<_>>();
    let versions = rows.iter().flat_map(|(location, _, _)| &location.server.supported_server_versions).filter(|row| accepts(&row.capability_base)).filter_map(|row| row.name.clone()).collect();
    let storage = rows.iter().flat_map(|(_, edition, _)| &edition.supported_storage_editions).filter(|row| accepts(&row.capability_base)).filter_map(|row| row.name.clone()).collect();
    let zones = rows.iter().flat_map(|(_, _, sku)| sku.supported_zones.iter().cloned()).collect();
    let hardware = rows
        .iter()
        .map(|(_, _, sku)| {
            let cpu = sku.v_cores.and_then(|count| u32::try_from(count).ok()).filter(|&cores| cores > 0);
            let memory = cpu.and_then(|cores| u64::try_from(sku.supported_memory_per_vcore_mb?).ok()?.checked_mul(MIB)?.checked_mul(u64::from(cores))).filter(|&bytes| bytes > 0);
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
