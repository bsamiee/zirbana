use core::num::NonZero;

use async_trait::async_trait;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Offer, OfferProvider, not_offered};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Offers {
    pub client: Client,
    pub region: String,
    pub at: Timestamp,
}

#[async_trait(?Send)]
impl OfferProvider for Offers {
    async fn list(&self, size: &str, _: Option<NonZero<u16>>) -> Result<Offer, ProviderError> {
        let Self { client, region, at } = self;
        let response = client.get::<Catalog>(["databases", "options"], &[]).await?;
        let missing = || not_offered(Provider::Digitalocean, size, region);
        let postgres = response.options.and_then(|engines| engines.pg).filter(|engine| engine.regions.iter().any(|listed| listed == region)).ok_or_else(missing)?;
        let support = postgres.layouts.iter().filter(|layout| layout.sizes.iter().any(|listed| listed == size)).map(|layout| layout.num_nodes.filter(|&nodes| nodes > 0).map(|nodes| nodes > 1));
        let high_availability = support
            .max_by_key(|outcome| match outcome {
                Some(false) => 0,
                None => 1,
                Some(true) => 2,
            })
            .ok_or_else(missing)?;
        let deadlines = response
            .version_availability
            .and_then(|engines| engines.pg)
            .into_iter()
            .flatten()
            .filter_map(|row| {
                let release = row.release?;
                Some([row.end_of_availability, row.end_of_life].into_iter().flatten().map(move |end| (release.clone(), end)))
            })
            .flatten()
            .into_group_map();
        let availability = postgres.versions.into_iter().map(|version| {
            let ends = deadlines.get(&version).into_iter().flatten().map(|end| end.parse::<Timestamp>());
            let (valid, invalid): (Vec<_>, Vec<_>) = ends.partition_result();
            match invalid.as_slice() {
                [] => Ok(valid.into_iter().all(|end| *at < end).then_some(version)),
                reasons => Err(format!("PostgreSQL {version} has unreadable availability: {}", reasons.iter().format(", "))),
            }
        });
        let (available, mut warnings): (Vec<_>, Vec<_>) = availability.partition_result();
        warnings.extend(high_availability.is_none().then(|| format!("High availability support is unreported for {size}")));
        Ok(Offer { versions: available.into_iter().flatten().collect(), high_availability, warnings, ..Offer::default() })
    }
}

#[derive(Deserialize)]
struct Catalog {
    options: Option<Engines<Engine>>,
    version_availability: Option<Engines<Vec<Version>>>,
}

#[derive(Deserialize)]
struct Engines<T> {
    pg: Option<T>,
}

#[derive(Deserialize)]
struct Engine {
    #[serde(default)]
    regions: Vec<String>,
    #[serde(default)]
    versions: Vec<String>,
    #[serde(default)]
    layouts: Vec<Layout>,
}

#[derive(Deserialize)]
struct Layout {
    num_nodes: Option<u32>,
    #[serde(default)]
    sizes: Vec<String>,
}

#[derive(Deserialize)]
struct Version {
    #[serde(rename = "version")]
    release: Option<String>,
    end_of_availability: Option<String>,
    end_of_life: Option<String>,
}
