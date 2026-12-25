use http::StatusCode;
use http::header::AUTHORIZATION;
use itertools::Itertools;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{Call, Objects, at, json as answered, merged, text};
use crate::internet::{Reply, reply};

// --- [VALUES] --------------------------------------------------------------------------

const UNIQUE: [(&str, &str); 7] = [("databases", "name"), ("domains", "name"), ("volumes", "name"), ("vpc_peerings", "name"), ("vpcs", "name"), ("vpcs", "ip_range"), ("subnets", "ip_range")];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let path = path.get(1..).unwrap_or_default();
    let place = path.join("/");
    let missing = || failed(StatusCode::NOT_FOUND, "The resource you were accessing could not be found.");
    let team = call.headers.get(AUTHORIZATION).and_then(|login| login.to_str().ok()?.strip_prefix("Bearer ")).unwrap_or_default();
    match (method, path) {
        ("GET", ["account"]) => answered(StatusCode::OK, &json!({ "account": { "status": "active", "team": { "uuid": team } } })),
        _ if team != "token" => missing(),
        ("POST", ["tags"]) => answered(StatusCode::CREATED, &json!({ "tag": call.body })),
        ("POST", ["tags", tag, "resources"]) => {
            at(&call.body, "/resources").as_array().into_iter().flatten().for_each(|named| tagged(objects, named, tag));
            reply(StatusCode::NO_CONTENT, "")
        }
        ("DELETE", ["tags", tag]) => {
            objects.held.values_mut().filter_map(|held| held.get_mut("tags")?.as_array_mut()).for_each(|tags| tags.retain(|held| held.as_str() != Some(tag)));
            reply(StatusCode::NO_CONTENT, "")
        }
        ("POST", ["droplets", id, "actions"]) if text(&call.body, "/type") == "snapshot" => {
            drop(created(objects, "snapshots", &json!({ "name": at(&call.body, "/name"), "resource_id": id, "resource_type": "droplet" })));
            answered(StatusCode::CREATED, &json!({ "action": acted(objects) }))
        }
        ("POST", ["volumes", id, "snapshots"]) => {
            let taken = merged(json!({ "resource_id": id, "resource_type": "volume" }), &call.body);
            answered(StatusCode::CREATED, &json!({ "snapshot": created(objects, "snapshots", &taken) }))
        }
        ("POST" | "DELETE", ["firewalls", id, "rules"]) => {
            let held = objects.held.get_mut(&format!("firewalls/{id}")).and_then(|firewall| firewall["inbound_rules"].as_array_mut());
            let changed = at(&call.body, "/inbound_rules").as_array().cloned().unwrap_or_default();
            held.into_iter().for_each(|rules| if method == "POST" { rules.extend(changed.iter().cloned()) } else { withdraw(rules, &changed) });
            reply(StatusCode::NO_CONTENT, "")
        }
        ("PUT", ["databases", id, "resize" | "firewall"]) => objects.edit(&format!("databases/{id}"), &call.body).map_or_else(missing, |_| reply(StatusCode::NO_CONTENT, "")),
        ("POST", ["databases"]) if call.body.get("backup_restore").is_some_and(|copy| objects.within("databases").all(|held| held["name"] != copy["database_name"])) => missing(),
        ("POST", [.., collection]) => {
            let is_taken = |(kind, field): &(&str, &str)| kind == collection && objects.within(&place).any(|held| Some(&held[*field]) == call.body.get(*field));
            if UNIQUE.iter().any(is_taken) {
                return failed(StatusCode::UNPROCESSABLE_ENTITY, "it is already in use");
            }
            let made = created(objects, &place, &bare(path, &call.body));
            let started = (*collection == "droplets").then(|| acted(objects));
            answered(StatusCode::CREATED, &json!({ (singular(collection)): made, "links": { "actions": started.as_slice() } }))
        }
        ("GET" | "PUT" | "PATCH", [.., collection, _]) if path.len() % 2 == 0 => {
            let found = if method == "GET" { objects.held.get(&place).cloned() } else { objects.edit(&place, &bare(path, &call.body)) };
            found.map_or_else(missing, |held| answered(StatusCode::OK, &json!({ (singular(collection)): held })))
        }
        ("GET", [.., collection]) => {
            let is_asked = |held: &&Value| match *collection {
                "droplets" => held["size_slug"].as_str().is_some_and(|size| size.starts_with("gpu-")) == (call.asks("type") == Some("gpus")),
                "snapshots" => call.asks("resource_type").is_none_or(|kind| held["resource_type"] == kind),
                "records" => {
                    let zone = path.get(1).copied().unwrap_or_default();
                    let full = Some(text(held, "/name")).filter(|name| *name != "@").map_or_else(|| zone.to_owned(), |name| format!("{name}.{zone}"));
                    call.asks("name").is_none_or(|name| name == full)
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
        _ => missing(),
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

fn bare(path: &[&str], stated: &Value) -> Value {
    let target = at(stated, "/data").as_str().filter(|_| text(stated, "/type") != "TXT" && text(stated, "/tag") != "iodef");
    let target = target.map(|target| target.trim_end_matches('.')).map(|target| if path.get(1) == Some(&target) { "@" } else { target });
    target.map_or_else(|| stated.clone(), |target| merged(stated.clone(), &json!({ "data": target })))
}

fn singular(collection: &str) -> &str { collection.strip_suffix('s').unwrap_or(collection) }

fn failed(status: StatusCode, message: &str) -> Reply { answered(status, &json!({ "id": status.canonical_reason(), "message": message })) }

fn acted(objects: &mut Objects) -> Value {
    let id = objects.number();
    let action = json!({ "id": id, "status": "completed" });
    objects.hold(format!("actions/{id}"), action.clone());
    action
}

fn created(objects: &mut Objects, collection: &str, stated: &Value) -> Value {
    let kind = collection.rsplit('/').next().unwrap_or_default();
    let (number, published) = (objects.number(), objects.published(kind));
    let named = |(field, value): (&String, &Value)| {
        let is_slug = value.is_string() && at(&published, &format!("/{field}/slug")).is_string();
        (field.clone(), if is_slug { json!({ "slug": value }) } else { value.clone() })
    };
    let stated = stated.as_object().into_iter().flatten().map(named).collect::<Map<_, _>>();
    let (field, id) = match kind {
        "domains" => ("name", stated.get("name").cloned().unwrap_or_default()),
        "reserved_ips" => ("ip", json!(format!("203.0.113.{number}"))),
        _ if at(&published, "/id").is_number() => ("id", json!(number)),
        _ => ("id", json!(Uuid::from_u128(number.into()).to_string())),
    };
    let object = merged(merged(published, &stated.into()), &json!({ (field): id }));
    let place = format!("{collection}/{}", id.as_str().map_or_else(|| id.to_string(), str::to_owned));
    objects.hold(&place, object.clone());
    match kind {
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
    let collection = match text(named, "/resource_type") {
        "image" | "volume_snapshot" => "snapshots".to_owned(),
        kind => format!("{kind}s"),
    };
    let held = objects.held.get_mut(&format!("{collection}/{}", text(named, "/resource_id")));
    held.and_then(|held| held["tags"].as_array_mut()).into_iter().for_each(|tags| tags.push(tag.into()));
}
