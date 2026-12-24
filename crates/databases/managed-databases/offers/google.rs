use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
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
        let region = self.location().region.as_deref().unwrap_or_default();
        let (tiers, flags) = join(self.client.open(SqlTiersService::builder()), self.client.open(SqlFlagsService::builder())).await;
        let (tiers, flags) = (tiers?, flags?);
        let versions = terms.major.map_or_default(|major| format!("POSTGRES_{major}"));
        let (tiers, flags) = futures::join!(tiers.list().set_project(&self.id).send(), flags.list().set_database_version(versions).send());
        let tiers = tiers.map_err(ProviderError::sdk(Provider::Google, "list Cloud SQL tiers"))?;
        let flags = flags.map_err(ProviderError::sdk(Provider::Google, "list Cloud SQL PostgreSQL parameters"));
        let is_regional = |regions: &[String]| regions.iter().any(|listed| listed == region);
        let offered = tiers.items.iter().filter(|tier| tier.tier == terms.size && (tier.region.is_empty() || is_regional(&tier.region))).max_by_key(|tier| is_regional(&tier.region));
        Ok(offered.map(|tier| {
            let missing = "The Cloud SQL tier catalog omits PostgreSQL release compatibility, zones, storage classes, vCPU count, price, extensions, high availability and replica support";
            let unplaced = tier.region.is_empty().then(|| "The Cloud SQL tier catalog omitted the available regions for this tier".to_owned());
            let warnings = iter::once(missing.to_owned()).chain(unplaced).chain(flags.as_ref().err().map(ToString::to_string)).collect();
            let parameters = flags.into_iter().flat_map(|flags| flags.items).filter_map(parameter).collect::<BTreeMap<_, _>>();
            Offer {
                engine: terms.engine.clone(),
                versions: parameters.values().flat_map(|parameter| parameter.versions.iter().cloned()).collect(),
                memory_bytes: u64::try_from(tier.ram).ok().filter(|bytes| *bytes > 0),
                parameters,
                warnings,
                ..
            }
        }))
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
