use google_cloud_sql_v1::client::SqlTiersService;
use zirbana_document::google::CloudSql;

use super::Catalog;
use crate::{Accounts, Provider, VendorsError, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(target: &CloudSql, accounts: &Accounts<'_>) -> Result<Catalog, VendorsError> {
    let provider = Provider::Google;
    let credential = accounts.google(format!("Cloud SQL PostgreSQL {} in {}/{}", target.tier, target.project, target.region)).await?;
    let client = SqlTiersService::builder().with_credentials(credential).build().await.map_err(sdk(provider, "open the Cloud SQL tiers client"))?;
    let response = client.list().set_project(&target.project).send().await.map_err(sdk(provider, "list Cloud SQL tiers"))?;
    let (tier, regional) = response
        .items
        .iter()
        .filter(|tier| tier.tier == target.tier)
        .filter_map(|tier| {
            let regional = tier.region.contains(&target.region);
            (regional || tier.region.is_empty()).then_some((tier, regional))
        })
        .max_by_key(|(_, regional)| *regional)
        .ok_or_else(|| VendorsError::MissingOffering { provider, sku: target.tier.clone(), location: format!("{}/{}", target.project, target.region) })?;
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
