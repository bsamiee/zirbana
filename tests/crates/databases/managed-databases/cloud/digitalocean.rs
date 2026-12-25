use std::collections::BTreeSet;

use axum::http::{Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Holdings, Instance, Refused, Reply};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Order {
    name: String,
    engine: String,
    #[serde(rename = "version")]
    _version: Option<String>,
    size: String,
    num_nodes: u32,
    #[serde(rename = "region")]
    _region: String,
    storage_size_mib: Option<u64>,
    #[serde(rename = "private_network_uuid")]
    _network: Option<Uuid>,
    #[serde(default)]
    rules: Vec<Rule>,
    #[serde(default)]
    tags: Vec<String>,
    backup_restore: Option<Origin>,
}

#[derive(Deserialize)]
struct Rule {
    #[serde(rename = "type")]
    kind: String,
    value: String,
}

#[derive(Deserialize)]
struct Origin {
    database_name: String,
    backup_created_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resize {
    size: String,
    num_nodes: u32,
    storage_size_mib: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Firewall {
    rules: Vec<Rule>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(cloud: &mut Holdings, method: &Method, path: &str, body: &[u8]) -> Reply {
    cloud.writes.extend((*method != Method::GET).then(|| format!("{method} {path}")));
    match written(cloud, method, path, body) {
        Ok(None) => (StatusCode::NO_CONTENT, String::new()),
        Ok(Some(found)) => (if *method == Method::POST { StatusCode::CREATED } else { StatusCode::OK }, found.to_string()),
        Err(Refused::Absent) => (StatusCode::NOT_FOUND, json!({ "id": "not_found", "message": "cluster not found" }).to_string()),
        Err(refused) => (StatusCode::UNPROCESSABLE_ENTITY, json!({ "id": "unprocessable_entity", "message": format!("{refused:?}") }).to_string()),
    }
}

fn written(cloud: &mut Holdings, method: &Method, path: &str, body: &[u8]) -> Result<Option<Value>, Refused> {
    let place = path.strip_prefix("/v2/databases").ok_or(Refused::Absent)?.split('/').skip(1).collect::<Vec<_>>();
    match (method.as_str(), place.as_slice()) {
        ("GET", []) => Ok(Some(json!({ "databases": cloud.servers.iter().map(described).collect::<Vec<_>>(), "links": {}, "meta": { "total": cloud.servers.len() } }))),
        ("GET", [id]) => cloud.servers.get_key_value(*id).map(|held| Some(json!({ "database": described(held) }))).ok_or(Refused::Absent),
        ("POST", []) => {
            let Order { name, engine, size, num_nodes, storage_size_mib, rules, tags, backup_restore, .. } = decoded(body)?;
            backup_restore.as_ref().is_none_or(|origin| cloud.named(&origin.database_name).is_some()).ok_or(Refused::Absent)?;
            let restored = backup_restore.map(|origin| (origin.database_name, origin.backup_created_at));
            let ordered = Instance { name, engine, size, nodes: num_nodes, storage_gib: storage_size_mib.map_or(20, gibibytes), sources: stated(rules), tags, restored, ..Instance::default() };
            let (id, starting) = (Uuid::new_v4().to_string(), Instance { state: Some("creating"), ..ordered.clone() });
            cloud.create(id.clone(), ordered)?;
            Ok(Some(json!({ "database": described((&id, &starting)) })))
        }
        ("PUT", [id, "resize"]) => {
            let Resize { size, num_nodes, storage_size_mib } = decoded(body)?;
            cloud.resize(id, Some(size), Some(num_nodes), storage_size_mib.map(gibibytes)).map(|()| None)
        }
        ("PUT", [id, "firewall"]) => {
            let Firewall { rules } = decoded(body)?;
            cloud.servers.get_mut(*id).ok_or(Refused::Absent)?.sources = stated(rules);
            Ok(None)
        }
        ("DELETE", [id]) => cloud.servers.remove(*id).map(|_| None).ok_or(Refused::Absent),
        _ => Err(Refused::Absent),
    }
}

fn decoded<T: DeserializeOwned>(body: &[u8]) -> Result<T, Refused> { T::deserialize(&mut serde_json::Deserializer::from_slice(body)).map_err(|_| Refused::Invalid) }

const fn gibibytes(mebibytes: u64) -> u64 { mebibytes / 1_024 }

fn stated(rules: Vec<Rule>) -> BTreeSet<String> { rules.into_iter().map(|Rule { kind, value }| format!("{kind}:{value}")).collect() }

fn described((id, held): (&String, &Instance)) -> Value {
    let rules = held.sources.iter().filter_map(|rule| rule.split_once(':')).map(|(kind, value)| json!({ "uuid": Uuid::new_v4(), "cluster_uuid": id, "type": kind, "value": value }));
    json!({
        "id": id, "name": held.name, "engine": held.engine, "version": "18", "size": held.size, "num_nodes": held.nodes, "storage_size_mib": held.storage_gib * 1_024,
        "region": "us-east-1", "status": held.state.unwrap_or("online"), "private_network_uuid": "", "tags": held.tags, "rules": rules.collect::<Vec<_>>(),
    })
}
