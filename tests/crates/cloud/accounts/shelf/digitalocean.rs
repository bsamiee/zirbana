use http::StatusCode;
use itertools::Itertools;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{Call, Objects, at, json as answered, merged};
use crate::internet::{Reply, reply};

// --- [VALUES] --------------------------------------------------------------------------

const UNIQUE: [(&str, &str); 7] = [("databases", "name"), ("domains", "name"), ("volumes", "name"), ("vpc_peerings", "name"), ("vpcs", "name"), ("vpcs", "ip_range"), ("subnets", "ip_range")];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let path = path.get(1..).unwrap_or_default();
    let place = path.iter().join("/");
    match (method, path) {
        ("GET", ["account"]) => answered(StatusCode::OK, &json!({ "account": { "status": "active", "team": { "uuid": "5df3e3004a17e242b7c20ca6c9fc25b701a47ece" } } })),
        ("POST", ["tags"]) => answered(StatusCode::CREATED, &json!({ "tag": call.body })),
        ("POST", ["tags", tag, "resources"]) => {
            at(&call.body, "/resources").as_array().into_iter().flatten().for_each(|named| tagged(objects, named, tag));
            reply(StatusCode::NO_CONTENT, "")
        }
        ("POST", ["droplets", id, "actions"]) if at(&call.body, "/type") == "snapshot" => {
            let taken = json!({ "name": at(&call.body, "/name"), "resource_id": id, "resource_type": "droplet", "regions": ["fra1"], "tags": [] });
            created(objects, "snapshots", &taken);
            answered(StatusCode::CREATED, &json!({ "action": { "id": 36_804_636, "status": "completed", "type": "snapshot" } }))
        }
        ("POST", ["volumes", id, "snapshots"]) => {
            let taken = merged(json!({ "resource_id": id, "resource_type": "volume", "regions": ["fra1"] }), &call.body);
            answered(StatusCode::CREATED, &json!({ "snapshot": created(objects, "snapshots", &taken) }))
        }
        ("POST" | "DELETE", ["firewalls", id, "rules"]) => {
            let held = objects.held.get_mut(&format!("firewalls/{id}")).and_then(|firewall| firewall["inbound_rules"].as_array_mut());
            let changed = at(&call.body, "/inbound_rules").as_array().cloned().unwrap_or_default();
            held.into_iter().for_each(|rules| if method == "POST" { rules.extend(changed.iter().cloned()) } else { withdraw(rules, &changed) });
            reply(StatusCode::NO_CONTENT, "")
        }
        ("PUT", ["databases", id, "resize" | "firewall"]) =>
            objects.edit(&format!("databases/{id}"), &call.body).map_or_else(|| failed(StatusCode::NOT_FOUND, "not found"), |_| reply(StatusCode::NO_CONTENT, "")),
        ("PUT" | "PATCH", _) => objects.edit(&place, &undotted(&call.body)).map_or_else(|| failed(StatusCode::NOT_FOUND, "not found"), |held| answered(StatusCode::OK, &json!({ "changed": held }))),
        ("POST", ["databases"]) if call.body.get("backup_restore").is_some_and(|copy| objects.within("databases").all(|held| held["name"] != copy["database_name"])) =>
            failed(StatusCode::NOT_FOUND, "cluster not found"),
        ("POST", [.., collection]) => {
            let mut unique = UNIQUE.into_iter().filter(|(kind, _)| kind == collection);
            if unique.any(|(_, field)| objects.within(&place).any(|held| Some(&held[field]) == call.body.get(field))) {
                return failed(StatusCode::UNPROCESSABLE_ENTITY, "it is already in use");
            }
            let made = created(objects, &place, &undotted(&call.body));
            answered(StatusCode::CREATED, &json!({ (singular(collection)): made }))
        }
        ("GET", [.., collection, _]) if path.len() % 2 == 0 => objects
            .held
            .get(&place)
            .map_or_else(|| failed(StatusCode::NOT_FOUND, "The resource you were accessing could not be found."), |held| answered(StatusCode::OK, &json!({ (singular(collection)): held }))),
        ("GET", [.., collection]) => {
            let is_asked = |held: &&Value| match *collection {
                "droplets" => held["size_slug"].as_str().is_some_and(|size| size.starts_with("gpu-")) == (call.asks("type") == Some("gpus")),
                "snapshots" => call.asks("resource_type").is_none_or(|kind| held["resource_type"] == kind),
                "records" => {
                    let zone = path.get(1).copied().unwrap_or_default();
                    let full = held["name"].as_str().filter(|name| *name != "@").map_or_else(|| zone.to_owned(), |name| format!("{name}.{zone}"));
                    call.asks("type").is_none_or(|kind| held["type"] == kind) && call.asks("name").is_none_or(|name| name == full)
                }
                _ => true,
            };
            let listed = objects.within(&place).filter(is_asked).collect_vec();
            let [page, size] = [("page", 1), ("per_page", 20)].map(|(field, default)| call.asks(field).and_then(|count| count.parse().ok()).unwrap_or(default));
            let kept = call.query.iter().filter(|(field, _)| *field != "page").format_with("", |(field, value), line| line(&format_args!("&{field}={value}")));
            let links = if page * size < listed.len() { json!({ "pages": { "next": format!("https://api.digitalocean.com/v2/{place}?page={}{kept}", page + 1) } }) } else { json!({}) };
            let rows = Some(listed.iter().skip((page - 1) * size).take(size).collect_vec()).filter(|rows| *collection != "databases" || !rows.is_empty());
            answered(StatusCode::OK, &json!({ (*collection): rows, "links": links, "meta": { "total": listed.len() } }))
        }
        ("DELETE", _) if objects.remove(&place).is_some() => reply(StatusCode::NO_CONTENT, ""),
        _ => failed(StatusCode::NOT_FOUND, "The resource you were accessing could not be found."),
    }
}

fn withdraw(rules: &mut Vec<Value>, closed: &[Value]) {
    for rule in &mut *rules {
        let matching = closed.iter().filter(|other| other["protocol"] == rule["protocol"] && other["ports"] == rule["ports"]);
        let sources = matching.filter_map(|other| at(other, "/sources/addresses").as_array()).flatten().cloned().collect_vec();
        rule.pointer_mut("/sources/addresses").and_then(Value::as_array_mut).into_iter().for_each(|held| held.retain(|source| !sources.contains(source)));
    }
    rules.retain(|rule| *at(rule, "/sources/addresses") != json!([]));
}

fn undotted(stated: &Value) -> Value {
    let target = at(stated, "/data").as_str().filter(|_| !matches!(at(stated, "/type").as_str(), Some("TXT")) && at(stated, "/tag") != "iodef");
    target.map_or_else(|| stated.clone(), |target| merged(stated.clone(), &json!({ "data": target.trim_end_matches('.') })))
}

fn singular(collection: &str) -> &str { collection.strip_suffix('s').unwrap_or(collection) }

fn failed(status: StatusCode, message: &str) -> Reply { answered(status, &json!({ "id": status.canonical_reason(), "message": message })) }

fn created(objects: &mut Objects, collection: &str, stated: &Value) -> Value {
    let kind = collection.rsplit('/').next().unwrap_or_default().to_owned();
    let (number, published) = (objects.number(), objects.published(&kind));
    let named = |(field, value): (&String, &Value)| {
        let is_slug = at(&published, &format!("/{field}/slug")).is_string() && value.is_string();
        (field.clone(), if is_slug { json!({ "slug": value }) } else { value.clone() })
    };
    let stated = stated.as_object().into_iter().flatten().map(named).collect::<Map<_, _>>();
    let (field, id) = match kind.as_str() {
        "droplets" | "records" => ("id", json!(number)),
        "domains" => ("name", stated.get("name").cloned().unwrap_or_default()),
        "databases" => ("id", json!(Uuid::from_u128(number.into()).to_string())),
        "reserved_ips" => ("ip", json!(format!("203.0.113.{number}"))),
        "reserved_ipv6" => ("ip", json!(format!("2001:db8::{number}"))),
        _ => ("id", json!(number.to_string())),
    };
    let fixed = match kind.as_str() {
        "firewalls" => json!({ (field): id, "droplet_ids": [] }),
        "routes" => json!({ (field): id, "modifiable": true }),
        _ => json!({ (field): id }),
    };
    let object = merged(merged(published, &stated.into()), &fixed);
    let place = format!("{collection}/{}", id.as_str().map_or_else(|| id.to_string(), str::to_owned));
    objects.hold(&place, object.clone());
    match kind.as_str() {
        "domains" => {
            let servers = ["ns1", "ns2", "ns3"].map(|server| json!({ "data": format!("{server}.digitalocean.com") }));
            servers.into_iter().chain([json!({ "type": "SOA", "data": null })]).for_each(|record| drop(created(objects, &format!("{place}/records"), &record)));
        }
        "vpcs" => drop(created(objects, &format!("{place}/subnets"), &json!({ "name": "default", "ip_range": at(&object, "/ip_range"), "region": at(&object, "/region"), "default": true }))),
        _ => (),
    }
    object
}

fn tagged(objects: &mut Objects, named: &Value, tag: &str) {
    let collection = match named["resource_type"].as_str() {
        Some("droplet") => "droplets",
        Some("volume") => "volumes",
        Some("database") => "databases",
        _ => "snapshots",
    };
    let held = objects.held.get_mut(&format!("{collection}/{}", named["resource_id"].as_str().unwrap_or_default()));
    held.and_then(|held| held["tags"].as_array_mut()).into_iter().for_each(|tags| tags.push(tag.into()));
}
