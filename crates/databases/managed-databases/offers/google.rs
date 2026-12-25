use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use async_trait::async_trait;
use bytesize::MIB;
use futures::future::join;
use google_cloud_sql_v1::client::{SqlFlagsService, SqlTiersService};
use google_cloud_sql_v1::model::{Flag, SqlFlagType};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Provider, ProviderError, Scope};

use super::{Catalog, Offer, Parameter, Terms};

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
            listed.map_err(ProviderError::sdk(Provider::Google, "list the PostgreSQL parameters of Cloud SQL"))
        };
        let (tiers, flags) = join(tiers, flags).await;
        let tiers = tiers?.items.into_iter().filter(|tier| tier.tier == size).collect::<Vec<_>>();
        let (vcpus, stated) = shape(size);
        let memory_bytes = tiers.iter().find_map(|tier| u64::try_from(tier.ram).ok().filter(|bytes| *bytes > 0)).or(stated);
        let is_placed = tiers.iter().any(|tier| tier.region.iter().any(|listed| listed == region));
        let is_unplaced = memory_bytes.is_some() && tiers.iter().all(|tier| tier.region.is_empty());
        let missing = "Cloud SQL lists no release compatibility, zones, storage types, price or extensions for a tier".to_owned();
        let unplaced = (!is_placed).then(|| format!("Cloud SQL does not state whether {region} offers {size}"));
        let warnings = iter::once(missing).chain(unplaced).chain(flags.as_ref().err().map(|error| Report::new(error).to_string())).collect();
        let parameters = flags.into_iter().flat_map(|flags| flags.items).filter_map(parameter).collect::<BTreeMap<_, _>>();
        Ok((is_placed || is_unplaced).then(|| Offer {
            engine: terms.engine.clone(),
            versions: parameters.values().flat_map(|parameter| parameter.versions.iter().cloned()).collect(),
            high_availability: Some(true),
            replicas: Some(true),
            memory_bytes,
            vcpus,
            parameters,
            warnings,
            ..
        }))
    }
}

fn shape(size: &str) -> (Option<u32>, Option<u64>) {
    match *size.split('-').collect::<Vec<_>>() {
        ["db", "custom", cpus, memory] | ["db", "custom", _, cpus, memory] => (cpus.parse().ok(), memory.parse::<u64>().ok().and_then(|mebibytes| mebibytes.checked_mul(MIB))),
        ["db", "f1" | "g1", _] => (Some(1), None),
        [.., cpus] => (cpus.parse().ok(), None),
        [] => (None, None),
    }
}

fn parameter(flag: Flag) -> Option<(String, Parameter)> {
    let versions = flag.applies_to.iter().filter_map(|code| code.name()?.strip_prefix("POSTGRES_").map(str::to_owned)).collect::<BTreeSet<_>>();
    let parameter = Parameter {
        kind: Some(flag.r#type).filter(|kind| *kind != SqlFlagType::Unspecified).and_then(|kind| kind.name().map(str::to_owned)),
        versions,
        allowed_strings: flag.allowed_string_values.into_iter().collect(),
        allowed_integers: flag.allowed_int_values.into_iter().collect(),
        minimum: flag.min_value,
        maximum: flag.max_value,
        restart_required: flag.requires_restart,
    };
    (!parameter.versions.is_empty()).then_some((flag.name, parameter))
}
