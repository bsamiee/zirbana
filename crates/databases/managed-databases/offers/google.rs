use core::iter;
use std::error::Report;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::MIB;
use futures::future::join3;
use google_cloud_sql_v1::client::{SqlFlagsService, SqlTiersService};
use google_cloud_sql_v1::model::{Flag, Tier};
use rust_decimal::Decimal;
use zirbana_accounts::{Provider, ProviderError, Scope, google::Project};
use zirbana_costs::prices::{Estimate, google::Meters};

use super::{Catalog, Offer, Terms};

// --- [VALUES] --------------------------------------------------------------------------

const CLOUD_SQL: &str = "9662-B51E-5089";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    async fn lookup(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (size, region) = (terms.size, self.region()?);
        let tiers = async || {
            let answer = self.client.open(SqlTiersService::builder()).await?.list().set_project(&self.id).send().await;
            answer.map(|answer| Arc::<[Tier]>::from(answer.items)).map_err(ProviderError::sdk(Provider::Google, "list the Cloud SQL tiers"))
        };
        let version = terms.major.map_or_default(|major| format!("POSTGRES_{major}"));
        let flags = async || {
            let answer = self.client.open(SqlFlagsService::builder()).await?.list().set_database_version(&version).send().await;
            answer.map(|answer| Arc::<[Flag]>::from(answer.items)).map_err(ProviderError::sdk(Provider::Google, "list the PostgreSQL releases of Cloud SQL"))
        };
        let cache = &self.client.cache;
        let (tiers, flags, meters) = join3(cache.get(&self.id, tiers), cache.get(&version, flags), Meters::read(&self.client, CLOUD_SQL, region, terms.at)).await;
        let tier = tiers?.iter().find(|tier| tier.tier == size).cloned().unwrap_or_default();
        let words = size.split('-').collect::<Vec<_>>();
        let (edition, vcpus, declared_memory) = match words.as_slice() {
            ["db", "custom", .., cpus, memory] => (Some(String::new()), cpus.parse::<u32>().ok(), memory.parse::<u64>().ok().map(|mebibytes| mebibytes.saturating_mul(MIB))),
            ["db", "n1", _, cpus] => (Some(String::new()), cpus.parse().ok(), None),
            ["db", "perf", "optimized", series, cpus] | ["db", series, _, cpus] => (Some(format!("Enterprise Plus {series} ")), cpus.parse().ok(), None),
            _ => (None, None, None),
        };
        let memory_bytes = u64::try_from(tier.ram).ok().filter(|bytes| *bytes > 0).or(declared_memory);
        let parts = edition.zip(vcpus).zip(memory_bytes).map(|((edition, vcpus), bytes)| {
            [("vCPU", Decimal::from(vcpus)), ("RAM", Decimal::from(bytes))].map(|(part, quantity)| (format!("Cloud SQL for PostgreSQL: Zonal - {edition}{part}"), quantity))
        });
        let unpriced = || Estimate { omissions: vec![format!("The price list does not say which rates {size} is billed at")], .. };
        let estimate = meters.as_ref().map_or_else(Estimate::unknown, |meters| parts.map_or_else(unpriced, |parts| meters.hourly(size, &parts)));
        let is_regional = tier.region.iter().any(|name| name == region);
        let region_unknown = memory_bytes.is_some() && tier.region.is_empty();
        let missing = "Cloud SQL lists no release compatibility, zones, storage types or extensions for a tier, and bills storage and a standby beside it".to_owned();
        let missing_region = region_unknown.then(|| format!("Cloud SQL does not state whether {region} offers {size}"));
        let notes = iter::once(missing).chain(missing_region).chain(flags.as_ref().err().map(|error| Report::new(error).to_string())).collect();
        let versions = flags.ok().map(|flags| {
            let releases = flags.iter().flat_map(|flag| &flag.applies_to);
            releases.filter_map(|release| release.name()?.strip_prefix("POSTGRES_").map(str::to_owned)).collect()
        });
        Ok((is_regional || region_unknown).then_some(Offer { engine: terms.engine, versions, memory_bytes, vcpus, estimate, notes, .. }))
    }
}
