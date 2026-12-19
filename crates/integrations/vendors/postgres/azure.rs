use azure_mgmt_postgresql::package_flexibleserver_2024_08_01::models::capability_base::Status;
use azure_mgmt_postgresql::package_flexibleserver_2024_08_01::models::flexible_server_capability::Restricted;
use azure_mgmt_postgresql::package_flexibleserver_2024_08_01::models::{CapabilityBase, FlexibleServerCapability};
use bytesize::MIB;
use futures::TryStreamExt;
use serde::Deserialize;
use zirbana_document::azure::FlexibleServer;

use super::Catalog;
use crate::azure::{ResourceManager, resource};
use crate::{Provider, VendorsError};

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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(target: &FlexibleServer, manager: &ResourceManager) -> Result<Catalog, VendorsError> {
    let path = ["providers", "Microsoft.DBforPostgreSQL", "locations", &target.region, "capabilities"];
    let url = resource(&target.subscription, &path, "2026-10-01")?;
    let pages = manager.list(url, |page: &mut Capabilities| page.next_link.take()).try_collect::<Vec<_>>().await?;
    let accepts = |base: &CapabilityBase| matches!(base.status, None | Some(Status::Available | Status::Default));
    let editions = pages.iter().flat_map(|page| &page.value).filter(|location| accepts(&location.server.capability_base)).flat_map(|location| {
        location
            .server
            .supported_server_editions
            .iter()
            .filter(|edition| accepts(&edition.capability_base) && edition.name.as_ref().is_some_and(|name| name.eq_ignore_ascii_case(&target.tier)))
            .map(move |edition| (location, edition))
    });
    let selected = editions.into_iter().find_map(|(location, edition)| {
        let sku = edition.supported_server_skus.iter().find(|sku| accepts(&sku.capability_base) && sku.name.as_ref().is_some_and(|name| name.eq_ignore_ascii_case(&target.size)))?;
        Some((location, edition, sku))
    });
    let (location, edition, sku) = selected.ok_or_else(|| VendorsError::MissingOffering {
        provider: Provider::Azure,
        sku: format!("PostgreSQL {}/{}", target.tier, target.size),
        location: format!("{}/{}", target.subscription, target.region),
    })?;
    let versions = location.server.supported_server_versions.iter().filter(|row| accepts(&row.capability_base)).filter_map(|row| row.name.clone()).collect();
    let storage = edition.supported_storage_editions.iter().filter(|row| accepts(&row.capability_base)).filter_map(|row| row.name.clone()).collect();
    let vcpus = sku.v_cores.and_then(|count| u32::try_from(count).ok());
    let memory_bytes = vcpus.and_then(|cores| u64::try_from(sku.supported_memory_per_vcore_mb?).ok()?.checked_mul(MIB)?.checked_mul(u64::from(cores)));
    let high_availability = (!sku.supported_ha_mode.is_empty()).then(|| sku.supported_ha_mode.iter().any(|mode| matches!(mode.as_str(), "SameZone" | "ZoneRedundant")));
    let mut restriction = location.features.iter().filter(|feature| matches!(feature.name.as_str(), "Restricted" | "OfferRestricted")).map(|feature| &feature.status).peekable();
    let legacy = restriction.peek().is_none().then_some(location.server.restricted.as_ref()).flatten();
    let unresolved = match restriction.chain(legacy).min_by_key(|status| match status {
        Restricted::Enabled => 0,
        Restricted::UnknownValue(_) => 1,
        Restricted::Disabled => 2,
    }) {
        Some(Restricted::Enabled) => vec![location.server.capability_base.reason.clone().unwrap_or_else(|| format!("Subscription restricted in {}", target.region))],
        Some(Restricted::Disabled) => Vec::new(),
        Some(Restricted::UnknownValue(_)) | None => vec![format!("No confirmed subscription restriction status for {}", target.region)],
    };
    Ok(Catalog { versions, zones: sku.supported_zones.iter().cloned().collect(), storage, high_availability, memory_bytes, vcpus, unresolved, ..Catalog::default() })
}
