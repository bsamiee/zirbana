use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use google_cloud_sql_v1::client::{SqlFlagsService, SqlTiersService};
use google_cloud_sql_v1::model::SqlFlagType;
use zirbana_accounts::google::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Offer, OfferProvider, Parameter, not_offered};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Offers {
    pub client: Client,
    pub project: String,
    pub region: String,
}

#[async_trait(?Send)]
impl OfferProvider for Offers {
    async fn list(&self, size: &str, major: Option<NonZero<u16>>) -> Result<Offer, ProviderError> {
        let provider = Provider::Google;
        let Self { client, project, region } = self;
        let catalog = client.open(async |credentials| SqlTiersService::builder().with_credentials(credentials).build().await).await?;
        let tiers = async { catalog.list().set_project(project).send().await.map_err(ProviderError::sdk(provider, "list Cloud SQL tiers")) };
        let flags = async {
            let flags = client.open(async |credentials| SqlFlagsService::builder().with_credentials(credentials).build().await).await?;
            let request = flags.list();
            let request = match major {
                Some(major) => request.set_database_version(format!("POSTGRES_{major}")),
                None => request,
            };
            request.send().await.map_err(ProviderError::sdk(provider, "list Cloud SQL PostgreSQL parameters"))
        };
        let (response, flags) = futures::join!(tiers, flags);
        let response = response?;
        let (tier, regional) = response
            .items
            .iter()
            .filter(|tier| tier.tier == size)
            .filter_map(|tier| {
                let regional = tier.region.iter().any(|listed| listed == region);
                (regional || tier.region.is_empty()).then_some((tier, regional))
            })
            .max_by_key(|(_, regional)| *regional)
            .ok_or_else(|| not_offered(provider, size, &format!("{project}/{region}")))?;
        let mut warnings: Vec<_> = [
            Some("The Cloud SQL tier catalog omits PostgreSQL release compatibility, zones, storage classes, vCPU count, high availability, and replica support"),
            (!regional).then_some("The Cloud SQL tier catalog omitted the available regions for this tier"),
        ]
        .into_iter()
        .flatten()
        .map(str::to_owned)
        .collect();
        warnings.extend(flags.as_ref().err().map(ToString::to_string));
        let parameters = flags
            .into_iter()
            .flat_map(|flags| flags.items)
            .filter_map(|flag| {
                let versions = flag.applies_to.iter().filter_map(|code| code.name()?.strip_prefix("POSTGRES_").map(str::to_owned)).collect::<BTreeSet<_>>();
                (!versions.is_empty()).then(|| {
                    (
                        flag.name,
                        Parameter {
                            kind: match flag.r#type {
                                SqlFlagType::Unspecified => None,
                                kind => kind.name().map(str::to_owned),
                            },
                            versions,
                            allowed_strings: flag.allowed_string_values.into_iter().collect(),
                            allowed_integers: flag.allowed_int_values.into_iter().collect(),
                            minimum: flag.min_value,
                            maximum: flag.max_value,
                            restart_required: flag.requires_restart,
                        },
                    )
                })
            })
            .collect::<BTreeMap<_, _>>();
        let versions = parameters.values().flat_map(|parameter: &Parameter| parameter.versions.iter().cloned()).collect();
        Ok(Offer { versions, memory_bytes: u64::try_from(tier.ram).ok().filter(|bytes| *bytes > 0), parameters, warnings, ..Offer::default() })
    }
}
