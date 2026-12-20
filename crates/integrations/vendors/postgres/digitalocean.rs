use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;

use super::Catalog;
use crate::account::Provider;
use crate::digitalocean::Api;
use crate::error::VendorsError;

// --- [CATALOG] -------------------------------------------------------------------------

#[derive(Deserialize)]
struct Offerings {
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

pub(super) async fn read(region: &str, size: &str, api: &Api, now: Timestamp) -> Result<Catalog, VendorsError> {
    let provider = Provider::Digitalocean;
    let response = api.get::<Offerings>(["databases", "options"], &[]).await?;
    let missing = || VendorsError::MissingOffering { provider, sku: format!("PostgreSQL {size}"), location: region.to_owned() };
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
            [] => Ok(valid.into_iter().all(|end| now < end).then_some(version)),
            reasons => Err(format!("PostgreSQL {version} has unreadable availability: {}", reasons.iter().format(", "))),
        }
    });
    let (available, mut unresolved): (Vec<_>, Vec<_>) = availability.partition_result();
    unresolved.extend(high_availability.is_none().then(|| format!("High availability support is unreported for {size}")));
    Ok(Catalog { versions: available.into_iter().flatten().collect(), high_availability, unresolved, ..Catalog::default() })
}

pub(super) async fn instance(spec: &zirbana_document::provider::digitalocean::Postgres, id: &str, api: &Api) -> Result<Option<super::Instance>, VendorsError> {
    #[derive(Deserialize)]
    struct Database {
        database: Cluster,
    }

    #[derive(Deserialize)]
    struct Cluster {
        id: uuid::Uuid,
        engine: String,
        version: Option<String>,
        size: Option<String>,
        status: Option<String>,
        region: String,
        num_nodes: Option<u32>,
        connection: Option<Connection>,
        private_connection: Option<Connection>,
    }

    #[derive(Deserialize)]
    struct Connection {
        host: Option<String>,
        port: Option<u16>,
    }

    let expected = id.parse::<uuid::Uuid>().map_err(crate::error::sdk(Provider::Digitalocean, "decode the cluster ID"))?;
    let cluster_id = expected.to_string();
    let Some(response) = api.find::<Database>(["databases", &cluster_id]).await? else { return Ok(None) };
    let cluster = response.database;
    (cluster.id == expected && cluster.region == spec.region && cluster.engine == "pg").then_some(()).ok_or_else(|| super::mismatch(Provider::Digitalocean, id, &spec.region))?;
    let endpoints = [(cluster.connection, false), (cluster.private_connection, true)]
        .into_iter()
        .filter_map(|(connection, private)| {
            let connection = connection?;
            let host = connection.host.filter(|host| !host.is_empty())?;
            let port = connection.port.filter(|&port| port != 0)?;
            Some(super::Endpoint { host, port, private: Some(private) })
        })
        .collect();
    Ok(Some(super::Instance {
        provider: Provider::Digitalocean,
        resource: cluster_id.clone(),
        immutable: Some(cluster_id),
        version: cluster.version,
        size: cluster.size,
        region: cluster.region,
        zone: None,
        state: cluster.status,
        role: super::Role::Primary,
        high_availability: cluster.num_nodes.filter(|&nodes| nodes > 0).map(|nodes| nodes > 1),
        endpoints,
        connector: None,
    }))
}
