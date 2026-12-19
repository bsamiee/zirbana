use jiff::Timestamp;
use zirbana_document::digitalocean::Postgres;

use super::Catalog;
use crate::{Provider, VendorsError, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(target: &Postgres, client: &rsdo::Client) -> Result<Catalog, VendorsError> {
    let provider = Provider::Digitalocean;
    let response = client.databases_list_options().await.map_err(sdk(provider, "list database options"))?.into_inner();
    let missing = || VendorsError::MissingOffering { provider, sku: format!("PostgreSQL {}", target.size), location: target.region.clone() };
    let postgres = response.options.and_then(|options| options.pg).filter(|pg| pg.regions.contains(&target.region)).ok_or_else(missing)?;
    let layouts = postgres.layouts.iter().filter(|layout| layout.sizes.contains(&target.size)).collect::<Vec<_>>();
    let [_, ..] = layouts.as_slice() else { return Err(missing()) };
    let nodes = layouts.iter().filter_map(|row| row.num_nodes).collect::<Vec<_>>();
    let high_availability = (nodes.len() == layouts.len()).then(|| nodes.iter().any(|&count| count > 1));
    let availability = response.version_availability.into_iter().flat_map(|versions| versions.pg);
    let deadlines = availability.filter_map(|row| Some((row.version?, row.end_of_availability.or(row.end_of_life)?)));
    let now = Timestamp::now();
    let mut catalog = Catalog { versions: postgres.versions.into_iter().collect(), high_availability, ..Catalog::default() };
    for (version, end) in deadlines {
        match end.parse::<Timestamp>() {
            Ok(date) if date <= now => {
                catalog.versions.remove(&version);
            }
            Ok(_) => {}
            Err(error) => catalog.unresolved.push(format!("PostgreSQL {version} availability ends at {end}: {error}")),
        }
    }
    Ok(catalog)
}
