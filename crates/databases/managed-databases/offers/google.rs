use core::iter;
use std::error::Report;

use async_trait::async_trait;
use bytesize::MIB;
use futures::future::join;
use google_cloud_sql_v1::client::{SqlFlagsService, SqlTiersService};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Provider, ProviderError, Scope};

use super::{Catalog, Offer, Terms};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    async fn list(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (size, region) = (terms.size, self.region()?);
        let tiers = async {
            let listed = self.client.open(SqlTiersService::builder()).await?.list().set_project(&self.id).send().await;
            listed.map_err(ProviderError::sdk(Provider::Google, "list the Cloud SQL tiers"))
        };
        let flags = async {
            let version = terms.major.map_or_default(|major| format!("POSTGRES_{major}"));
            let listed = self.client.open(SqlFlagsService::builder()).await?.list().set_database_version(version).send().await;
            listed.map_err(ProviderError::sdk(Provider::Google, "list the PostgreSQL releases of Cloud SQL"))
        };
        let (tiers, flags) = join(tiers, flags).await;
        let tier = tiers?.items.into_iter().find(|tier| tier.tier == size).unwrap_or_default();
        let (vcpus, stated) = match size.split('-').collect::<Vec<_>>().as_slice() {
            ["db", "custom", .., cpus, memory] => (cpus.parse().ok(), memory.parse::<u64>().ok().map(|mebibytes| mebibytes.saturating_mul(MIB))),
            parts => (parts.last().and_then(|cpus| cpus.parse().ok()), None),
        };
        let memory_bytes = u64::try_from(tier.ram).ok().filter(|bytes| *bytes > 0).or(stated);
        let is_placed = tier.region.iter().any(|listed| listed == region);
        let is_unplaced = memory_bytes.is_some() && tier.region.is_empty();
        let missing = "Cloud SQL lists no release compatibility, zones, storage types, price or extensions for a tier".to_owned();
        let unplaced = is_unplaced.then(|| format!("Cloud SQL does not state whether {region} offers {size}"));
        let notes = iter::once(missing).chain(unplaced).chain(flags.as_ref().err().map(|error| Report::new(error).to_string())).collect();
        let versions = flags.ok().map(|flags| {
            let releases = flags.items.into_iter().flat_map(|flag| flag.applies_to);
            releases.filter_map(|release| release.name()?.strip_prefix("POSTGRES_").map(str::to_owned)).collect()
        });
        Ok((is_placed || is_unplaced).then(|| Offer {
            engine: terms.engine.clone(),
            versions,
            high_availability: Some(true),
            replicas: Some(true),
            memory_bytes,
            vcpus,
            notes,
            ..
        }))
    }
}
