use core::iter;

use http::{StatusCode, header::AUTHORIZATION};
use itertools::Itertools;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{Call, Objects, array, at, json_reply, merged, page, text};
use crate::proxy::{Reply, reply};

// --- [VALUES] --------------------------------------------------------------------------

const UNIQUE: [(&str, &str); 7] = [("databases", "name"), ("domains", "name"), ("volumes", "name"), ("vpc_peerings", "name"), ("vpcs", "name"), ("vpcs", "ip_range"), ("subnets", "ip_range")];

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Objects {
    pub fn publish_rate(&mut self, group: &str, name: &str, attributes: &[(&str, &str)], unit: &str, rate: &str, cap: &str) {
        let attributes = attributes.iter().map(|(attribute, value)| json!({ "name": attribute, "value": value })).collect_vec();
        let price = json!({ "currency": "USD", "unit": unit, "rate": rate, "monthly_cap": cap });
        let number = self.next_id();
        self.insert(format!("catalog/{group}/{number:08}"), json!({ "sku": name, "display_name": name, "attributes": attributes, "prices": [price] }));
    }
}

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let path = path.get(1..).unwrap_or_default();
    let place = path.join("/");
    let missing = || failed(StatusCode::NOT_FOUND, "The resource you were accessing could not be found.");
    let team = call.headers.get(AUTHORIZATION).and_then(|login| login.to_str().ok()?.strip_prefix("Bearer ")).unwrap_or_default();
    match (method, path) {
        ("GET", ["account"]) => json_reply(StatusCode::OK, &json!({ "account": { "status": "active", "team": { "uuid": team } } })),
        _ if team != "token" => missing(),
        ("GET", ["databases", kind @ "options"] | ["account", kind @ "resource_limits"]) if let Some(limits) = objects.template(kind) => json_reply(StatusCode::OK, limits),
        ("GET", ["catalog", "product-groups", group, "skus"]) => {
            let listed = objects.values(&format!("catalog/{group}")).chain(objects.template(group)).collect_vec();
            let (shown, next) = page(call.parameter("page_token"), objects.page_size(100), listed.iter());
            let following = next.map_or_else(|| json!({}), |next| json!({ "next_page_token": next.to_string() }));
            let answer = merged(following, &json!({ "skus": shown }));
            if listed.is_empty() { missing() } else { json_reply(StatusCode::OK, &answer) }
        }
        ("POST", ["tags"]) => json_reply(StatusCode::CREATED, &json!({ "tag": call.body })),
        ("POST", ["tags", tag, "resources"]) => {
            array(&call.body, "/resources").iter().for_each(|named| tags_of(objects, named).into_iter().for_each(|tags| tags.push((*tag).into())));
            reply(StatusCode::NO_CONTENT, "")
        }
        ("DELETE", ["tags", tag, "resources"]) => {
            array(&call.body, "/resources").iter().for_each(|named| tags_of(objects, named).into_iter().for_each(|tags| tags.retain(|held| held.as_str() != Some(tag))));
            reply(StatusCode::NO_CONTENT, "")
        }
        ("DELETE", ["tags", tag]) => {
            objects.resources.values_mut().filter_map(|held| held.get_mut("tags")?.as_array_mut()).for_each(|tags| tags.retain(|held| held.as_str() != Some(tag)));
            reply(StatusCode::NO_CONTENT, "")
        }
        ("POST", ["droplets", id, "actions"]) if text(&call.body, "/type") == "snapshot" => {
            drop(create(objects, "snapshots", &json!({ "name": at(&call.body, "/name"), "resource_id": id, "resource_type": "droplet" })));
            json_reply(StatusCode::CREATED, &json!({ "action": complete_action(objects) }))
        }
        ("POST", ["droplets", id, "actions"]) if let Some(status) = power(text(&call.body, "/type")) => {
            let place = format!("droplets/{id}");
            match objects.resources.get(&place).map(|droplet| droplet["locked"] == true) {
                None => missing(),
                Some(true) => failed(StatusCode::UNPROCESSABLE_ENTITY, "Droplet already has a pending event."),
                Some(false) => {
                    objects.edit(&place, &json!({ "status": status }));
                    json_reply(StatusCode::CREATED, &json!({ "action": complete_action(objects) }))
                }
            }
        }
        ("POST", ["volumes", id, "actions"]) if text(&call.body, "/type") == "resize" => {
            let is_grown = objects.edit(&format!("volumes/{id}"), &json!({ "size_gigabytes": at(&call.body, "/size_gigabytes") })).is_some();
            is_grown.then(|| complete_action(objects)).map_or_else(missing, |action| json_reply(StatusCode::ACCEPTED, &json!({ "action": action })))
        }
        ("POST", ["volumes", id, "snapshots"]) => {
            let taken = merged(json!({ "resource_id": id, "resource_type": "volume" }), &call.body);
            json_reply(StatusCode::CREATED, &json!({ "snapshot": create(objects, "snapshots", &taken) }))
        }
        ("POST" | "DELETE", ["firewalls", id, "rules"]) => {
            let held = objects.resources.get_mut(&format!("firewalls/{id}")).and_then(|firewall| firewall["inbound_rules"].as_array_mut());
            let changed = array(&call.body, "/inbound_rules");
            held.into_iter().for_each(|rules| if method == "POST" { rules.extend(changed.iter().cloned()) } else { remove_sources(rules, changed) });
            reply(StatusCode::NO_CONTENT, "")
        }
        ("GET", ["databases", id, "ca"]) => {
            let authority = objects.resources.get(&format!("databases/{id}")).and_then(|_| objects.template("ca"));
            authority.map_or_else(missing, |authority| json_reply(StatusCode::OK, &json!({ "ca": authority })))
        }
        ("PUT", ["databases", id, change @ ("resize" | "firewall")]) => {
            let status = if *change == "resize" { StatusCode::ACCEPTED } else { StatusCode::NO_CONTENT };
            objects.edit(&format!("databases/{id}"), &call.body).map_or_else(missing, |_| reply(status, ""))
        }
        ("POST", ["databases"]) if call.body.get("backup_restore").is_some_and(|copy| objects.values("databases").all(|held| held["name"] != copy["database_name"])) => missing(),
        ("GET", ["databases", cluster, "pools"]) => {
            let pools = objects.values(&place).map(|pool| connected(objects, cluster, pool)).collect_vec();
            json_reply(StatusCode::OK, &json!({ "pools": pools }))
        }
        ("GET", ["databases", cluster, "pools", _]) => objects.get(&place).map_or_else(missing, |pool| json_reply(StatusCode::OK, &json!({ "pool": connected(objects, cluster, pool) }))),
        ("POST" | "PUT", ["databases", cluster, "pools", named @ ..]) => {
            let pool = format!("databases/{cluster}/pools/{}", named.first().copied().unwrap_or_else(|| text(&call.body, "/name")));
            let size = |pool: &Value| at(pool, "/size").as_u64().unwrap_or_default();
            let others = objects.rows(&format!("databases/{cluster}/pools")).filter(|(other, _)| **other != pool).map(|(_, other)| size(other)).sum::<u64>();
            let connections = objects.template("pooledConnections").and_then(Value::as_u64).unwrap_or_default();
            match (named.is_empty(), objects.get(&pool).is_some()) {
                _ if others + size(&call.body) > connections => failed(StatusCode::UNPROCESSABLE_ENTITY, "the pools of a cluster share its connections"),
                (true, true) => failed(StatusCode::UNPROCESSABLE_ENTITY, "it is already in use"),
                (false, false) => missing(),
                (true, false) => {
                    objects.stock("pools", &pool, &call.body);
                    let created = objects.get(&pool).map(|pool| connected(objects, cluster, pool));
                    json_reply(StatusCode::CREATED, &json!({ "pool": created }))
                }
                (false, true) => {
                    objects.edit(&pool, &call.body);
                    reply(StatusCode::NO_CONTENT, "")
                }
            }
        }
        ("POST", [.., collection]) => {
            let is_taken = |(kind, field): &(&str, &str)| kind == collection && objects.values(&place).any(|held| Some(&held[*field]) == call.body.get(*field));
            if UNIQUE.iter().any(is_taken) {
                return failed(StatusCode::UNPROCESSABLE_ENTITY, "it is already in use");
            }
            let copied = objects.resources.get(&format!("snapshots/{}", text(&call.body, "/snapshot_id"))).map(|snapshot| json!({ "size_gigabytes": snapshot["min_disk_size"] }));
            let inherited = match path {
                ["vpcs", vpc, "subnets"] => json!({ "region": objects.get(&format!("vpcs/{vpc}")).map(|vpc| &vpc["region"]) }),
                _ => json!({}),
            };
            let made = create(objects, &place, &merged(merged(inherited, &normalize_dns_target(path, &call.body)), &copied.unwrap_or_else(|| json!({}))));
            let started = (*collection == "droplets").then(|| complete_action(objects));
            json_reply(StatusCode::CREATED, &json!({ (singular(collection)): made, "links": { "actions": started.as_slice() } }))
        }
        ("GET" | "PUT" | "PATCH", [.., collection, _]) if path.len() % 2 == 0 => {
            let found = if method == "GET" { objects.resources.get(&place) } else { objects.edit(&place, &normalize_dns_target(path, &call.body)) };
            found.map_or_else(missing, |held| json_reply(StatusCode::OK, &json!({ (singular(collection)): held })))
        }
        ("GET", [.., collection]) => {
            let is_asked = |held: &&Value| match *collection {
                "droplets" => held["size_slug"].as_str().is_some_and(|size| size.starts_with("gpu-")) == (call.parameter("type") == Some("gpus")),
                "snapshots" => call.parameter("resource_type").is_none_or(|kind| held["resource_type"] == kind),
                "records" => {
                    let zone = path.get(1).copied().unwrap_or_default();
                    let full = Some(text(held, "/name")).filter(|name| *name != "@").map_or_else(|| zone.to_owned(), |name| format!("{name}.{zone}"));
                    call.parameter("name").is_none_or(|name| name == full)
                }
                _ => true,
            };
            let listed = objects.values(&place).filter(is_asked).collect_vec();
            let [page, size] = call.pagination(20);
            let kept = call.query.iter().filter(|(field, _)| *field != "page").format_with("", |(field, value), line| line(&format_args!("&{field}={value}")));
            let links = if page * size < listed.len() { json!({ "pages": { "next": format!("https://api.digitalocean.com/v2/{place}?page={}{kept}", page + 1) } }) } else { json!({}) };
            let rows = Some(listed.iter().skip((page - 1) * size).take(size).collect_vec()).filter(|rows| *collection != "databases" || !rows.is_empty());
            json_reply(StatusCode::OK, &json!({ (*collection): rows, "links": links, "meta": { "total": listed.len() } }))
        }
        ("DELETE", _) if objects.remove(&place).is_some() => reply(StatusCode::NO_CONTENT, ""),
        _ => missing(),
    }
}

fn connected(objects: &Objects, cluster: &str, pool: &Value) -> Value {
    let server = objects.get(&format!("databases/{cluster}")).or_else(|| objects.template("databases")).unwrap_or(&Value::Null);
    let connection = merged(at(server, "/connection").clone(), &json!({ "port": 25_061, "user": pool["user"], "database": pool["name"] }));
    merged(pool.clone(), &json!({ "connection": connection }))
}

fn power(action: &str) -> Option<&'static str> {
    match action {
        "power_on" => Some("active"),
        "power_off" | "shutdown" => Some("off"),
        _ => None,
    }
}

fn remove_sources(rules: &mut Vec<Value>, closed: &[Value]) {
    for rule in &mut *rules {
        let matching = closed.iter().filter(|other| other["protocol"] == rule["protocol"] && other["ports"] == rule["ports"]);
        let sources = matching.flat_map(|other| array(other, "/sources/addresses")).collect_vec();
        rule.pointer_mut("/sources/addresses").and_then(Value::as_array_mut).into_iter().for_each(|held| held.retain(|source| !sources.contains(&source)));
    }
    rules.retain(|rule| at(rule, "/sources/addresses").as_array().is_none_or(|sources| !sources.is_empty()));
}

fn normalize_dns_target(path: &[&str], stated: &Value) -> Value {
    let target = at(stated, "/data").as_str().filter(|_| text(stated, "/type") != "TXT" && text(stated, "/tag") != "iodef");
    let Some(name) = target.map(|value| value.trim_end_matches('.')) else { return stated.clone() };
    merged(stated.clone(), &json!({ "data": if path.get(1) == Some(&name) { "@" } else { name } }))
}

fn singular(collection: &str) -> &str { collection.strip_suffix('s').unwrap_or(collection) }

fn failed(status: StatusCode, message: &str) -> Reply { json_reply(status, &json!({ "id": status.canonical_reason(), "message": message })) }

fn complete_action(objects: &mut Objects) -> Value {
    let id = objects.next_id();
    let action = json!({ "id": id, "status": "completed" });
    objects.insert(format!("actions/{id}"), action.clone());
    action
}

fn create(objects: &mut Objects, collection: &str, stated: &Value) -> Value {
    let kind = collection.rsplit('/').next().unwrap_or_default();
    let (number, published) = (objects.next_id(), objects.template(kind).cloned().unwrap_or_default());
    let named = |(field, value): (&String, &Value)| {
        let is_slug = |place: &str| value.is_string() && at(&published, place).is_string();
        let (stated, repeated) = (if is_slug(&format!("/{field}/slug")) { json!({ "slug": value }) } else { value.clone() }, format!("{field}_slug"));
        iter::once((field.clone(), stated)).chain(is_slug(&format!("/{repeated}")).then(|| (repeated, value.clone())))
    };
    let stated = stated.as_object().into_iter().flatten().flat_map(named).collect::<Map<_, _>>();
    let (field, id) = match kind {
        "domains" => ("name", stated.get("name").cloned().unwrap_or_default()),
        "reserved_ips" => ("ip", json!(format!("203.0.113.{number}"))),
        _ if at(&published, "/id").is_number() => ("id", json!(number)),
        _ => ("id", json!(Uuid::from_u128(number.into()).to_string())),
    };
    let object = merged(merged(published, &stated.into()), &json!({ (field): id }));
    let place = format!("{collection}/{}", id.as_str().map_or_else(|| id.to_string(), str::to_owned));
    objects.insert(&place, object.clone());
    match kind {
        "domains" => {
            let servers = ["ns1", "ns2", "ns3"].map(|server| json!({ "data": format!("{server}.digitalocean.com") }));
            servers.into_iter().chain([json!({ "type": "SOA", "data": null })]).for_each(|record| drop(create(objects, &format!("{place}/records"), &record)));
        }
        "vpcs" => drop(create(objects, &format!("{place}/subnets"), &json!({ "name": "default", "ip_range": at(&object, "/ip_range"), "region": at(&object, "/region"), "default": true }))),
        _ => (),
    }
    object
}

fn tags_of<'held>(objects: &'held mut Objects, named: &Value) -> Option<&'held mut Vec<Value>> {
    let collection = match text(named, "/resource_type") {
        "image" | "volume_snapshot" => "snapshots".to_owned(),
        kind => format!("{kind}s"),
    };
    objects.resources.get_mut(&format!("{collection}/{}", text(named, "/resource_id")))?["tags"].as_array_mut()
}
