use itertools::Itertools;
use jiff::Timestamp;

use super::Catalog;
use crate::account::Provider;
use crate::error::{VendorsError, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read(region: &str, size: &str, client: &rsdo::Client) -> Result<Catalog, VendorsError> {
    let provider = Provider::Digitalocean;
    let response = client.databases_list_options().await.map_err(sdk(provider, "list database options"))?.into_inner();
    let missing = || VendorsError::MissingOffering { provider, sku: format!("PostgreSQL {size}"), location: region.to_owned() };
    let postgres = response.options.and_then(|options| options.pg).filter(|pg| pg.regions.iter().any(|listed| listed == region)).ok_or_else(missing)?;
    let mut layouts = postgres.layouts.iter().filter(|layout| layout.sizes.iter().any(|listed| listed == size)).peekable();
    layouts.peek().ok_or_else(missing)?;
    let high_availability = layouts.map(|layout| layout.num_nodes.map(|nodes| nodes > 1)).fold(Some(false), |known, layout| match (known, layout) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    });
    let now = Timestamp::now();
    let deadlines = response.version_availability.into_iter().flat_map(|versions| versions.pg).filter_map(|row| Some((row.version?, row.end_of_availability?))).into_group_map();
    let availability = postgres.versions.into_iter().map(|version| {
        let ends = deadlines.get(&version).into_iter().flatten().map(|end| end.parse::<Timestamp>());
        let (valid, invalid): (Vec<_>, Vec<_>) = ends.partition_result();
        match !invalid.is_empty() {
            true => Err(format!("PostgreSQL {version} has unreadable availability: {}", invalid.iter().format(", "))),
            false => Ok(valid.into_iter().all(|end| now < end).then_some(version)),
        }
    });
    let (available, unresolved): (Vec<_>, Vec<_>) = availability.partition_result();
    Ok(Catalog { versions: available.into_iter().flatten().collect(), high_availability, unresolved, ..Catalog::default() })
}
