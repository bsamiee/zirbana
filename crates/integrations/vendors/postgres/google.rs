use google_cloud_sql_v1::client::SqlTiersService;

use super::Catalog;
use crate::account::Provider;
use crate::error::{VendorsError, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read(project: &str, region: &str, tier_name: &str, credential: google_cloud_auth::credentials::Credentials) -> Result<Catalog, VendorsError> {
    let provider = Provider::Google;
    let client = SqlTiersService::builder().with_credentials(credential).build().await.map_err(sdk(provider, "open the Cloud SQL tiers client"))?;
    let response = client.list().set_project(project).send().await.map_err(sdk(provider, "list Cloud SQL tiers"))?;
    let (tier, regional) = response
        .items
        .iter()
        .filter(|tier| tier.tier == tier_name)
        .filter_map(|tier| {
            let regional = tier.region.iter().any(|listed| listed == region);
            (regional || tier.region.is_empty()).then_some((tier, regional))
        })
        .max_by_key(|(_, regional)| *regional)
        .ok_or_else(|| VendorsError::MissingOffering { provider, sku: tier_name.to_owned(), location: format!("{project}/{region}") })?;
    let unresolved = [
        Some("The Cloud SQL tier catalog omits PostgreSQL release compatibility, zones, storage classes, vCPU count, high availability, and replica support"),
        (!regional).then_some("The Cloud SQL tier catalog omitted the available regions for this tier"),
    ]
    .into_iter()
    .flatten()
    .map(str::to_owned)
    .collect();
    Ok(Catalog { memory_bytes: u64::try_from(tier.ram).ok().filter(|bytes| *bytes > 0), unresolved, ..Catalog::default() })
}
