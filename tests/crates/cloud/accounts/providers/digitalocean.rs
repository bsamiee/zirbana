use core::iter;

use http::StatusCode;
use itertools::Itertools;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Answered, Call, Objects, array, at, found, json_reply, merged, page, text};
use crate::proxy::reply;

// --- [VALUES] --------------------------------------------------------------------------

const UNIQUE: [(&str, &str); 7] = [("databases", "name"), ("domains", "name"), ("volumes", "name"), ("vpc_peerings", "name"), ("vpcs", "name"), ("vpcs", "ip_range"), ("subnets", "ip_range")];

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Objects {
    pub fn publish_rate(&mut self, group: &str, name: &str, attributes: &[(&str, &str)], unit: &str, rate: &str, cap: &str) {
        let attributes = attributes.iter().map(|(attribute, value)| json!({ "name": attribute, "value": value })).collect_vec();
        let price = json!({ "currency": "USD", "unit": unit, "rate": rate, "monthly_cap": cap });
        let number = self.next_id();
        self.insert(&format!("catalog/{group}/{number:08}"), json!({ "sku": name, "display_name": name, "attributes": attributes, "prices": [price] }));
    }
}

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Answered {
    let (method, path) = call.route();
    let path = path.get(1..).unwrap_or_default();
    let place = path.join("/");
    match (method, path) {
        ("GET", ["account"]) => Ok(found(&json!({ "account": { "status": "active", "team": { "uuid": call.token() } } }))),
        _ if call.token() != "token" => Err(StatusCode::NOT_FOUND),
        ("GET", ["databases", kind @ "options"] | ["account", kind @ "resource_limits"]) => objects.template(kind).map(found).ok_or(StatusCode::NOT_FOUND),
        ("GET", ["catalog", "product-groups", group, "skus"]) => {
            let listed = objects.values(&format!("catalog/{group}")).chain(objects.template(group).filter(|price| price["sku"].is_string())).collect_vec();
            (!listed.is_empty()).ok_or(StatusCode::NOT_FOUND)?;
            let (shown, next) = page(call.parameter("page_token"), objects.page_size(100), &listed);
            Ok(found(&json!({ "skus": shown, "next_page_token": next })))
        }
        ("POST", ["tags"]) => Ok(json_reply(StatusCode::CREATED, &json!({ "tag": call.body }))),
        ("POST" | "DELETE", ["tags", tag, "resources"]) => {
            for named in array(&call.body, "/resources") {
                let tags = tags_of(objects, named).ok_or(StatusCode::NOT_FOUND)?;
                tags.retain(|held| *held != **tag);
                tags.extend((method == "POST").then(|| json!(tag)));
            }
            Ok(reply(StatusCode::NO_CONTENT, ""))
        }
        ("DELETE", ["tags", tag]) => {
            objects.resources.values_mut().filter_map(|held| held.get_mut("tags")?.as_array_mut()).for_each(|tags| tags.retain(|held| *held != **tag));
            Ok(reply(StatusCode::NO_CONTENT, ""))
        }
        ("POST", [kind, id, "actions"]) => {
            act(objects, kind, id, &call.body)?;
            Ok(json_reply(StatusCode::CREATED, &json!({ "action": complete_action(objects) })))
        }
        ("POST", ["volumes", id, "snapshots"]) => {
            objects.get(&format!("volumes/{id}")).ok_or(StatusCode::NOT_FOUND)?;
            let taken = merged(json!({ "resource_id": id, "resource_type": "volume" }), &call.body);
            Ok(json_reply(StatusCode::CREATED, &json!({ "snapshot": create(objects, "snapshots", &taken)? })))
        }
        ("PUT", ["firewalls", _]) => {
            objects.get(&place).ok_or(StatusCode::NOT_FOUND)?;
            Ok(found(&json!({ "firewall": objects.create(&place, &call.body) })))
        }
        ("GET", ["databases", id, "ca"]) => {
            let authority = objects.get(&format!("databases/{id}")).and_then(|_| objects.get(&place).or_else(|| objects.template("ca")));
            authority.map(|authority| found(&json!({ "ca": authority }))).ok_or(StatusCode::NOT_FOUND)
        }
        ("POST", ["databases", id, "users", user, "reset_auth"]) => {
            let (cluster, password) = (format!("databases/{id}"), format!("{user}-{}", objects.next_id()));
            (*at(objects.get(&cluster).ok_or(StatusCode::NOT_FOUND)?, "/connection/user") == **user).ok_or(StatusCode::NOT_FOUND)?;
            let login = json!({ "password": password });
            objects.edit(&cluster, &json!({ "connection": login, "private_connection": login }));
            Ok(found(&json!({ "user": { "name": user, "role": "primary", "password": password } })))
        }
        ("PUT", ["databases", id, "resize" | "firewall"]) => objects.edit(&format!("databases/{id}"), &call.body).map(|_| reply(StatusCode::NO_CONTENT, "")).ok_or(StatusCode::NOT_FOUND),
        ("POST", ["databases"]) if call.body.get("backup_restore").is_some_and(|copy| objects.values("databases").all(|held| held["name"] != copy["database_name"])) => Err(StatusCode::NOT_FOUND),
        ("GET", ["databases", cluster, "pools"]) => {
            let pools = objects.values(&place).map(|pool| connected(objects, cluster, pool)).collect_vec();
            Ok(found(&json!({ "pools": pools })))
        }
        ("GET", ["databases", cluster, "pools", _]) => objects.get(&place).map(|pool| found(&json!({ "pool": connected(objects, cluster, pool) }))).ok_or(StatusCode::NOT_FOUND),
        ("POST" | "PUT", ["databases", cluster, "pools", named @ ..]) => {
            let pool = format!("databases/{cluster}/pools/{}", named.first().copied().unwrap_or_else(|| text(&call.body, "/name")));
            let size = |pool: &Value| at(pool, "/size").as_u64().unwrap_or_default();
            let others = objects.rows(&format!("databases/{cluster}/pools")).filter(|(other, _)| **other != pool).map(|(_, other)| size(other)).sum::<u64>();
            (Some(others + size(&call.body)) <= objects.template("pooledConnections").and_then(Value::as_u64)).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
            if !named.is_empty() {
                return objects.edit(&pool, &call.body).map(|_| reply(StatusCode::NO_CONTENT, "")).ok_or(StatusCode::NOT_FOUND);
            }
            objects.get(&pool).is_none().ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
            let created = objects.create(&pool, &call.body);
            Ok(json_reply(StatusCode::CREATED, &json!({ "pool": connected(objects, cluster, &created) })))
        }
        ("POST", [.., collection]) => {
            let parent = place.rsplit_once('/').map(|(parent, _)| objects.get(parent).ok_or(StatusCode::NOT_FOUND)).transpose()?;
            let inherited = parent.filter(|_| *collection == "subnets").map_or_else(|| json!({}), |vpc| json!({ "region": vpc["region"] }));
            let copied = objects.get(&format!("snapshots/{}", text(&call.body, "/snapshot_id"))).map(|snapshot| json!({ "size_gigabytes": snapshot["min_disk_size"] }));
            let assign = |droplet: &Value| objects.get(&format!("droplets/{droplet}")).map(|server| json!({ "droplet": { "id": droplet }, "region": server["region"] }));
            let assigned = call.body.get("droplet_id").map(|droplet| assign(droplet).ok_or(StatusCode::UNPROCESSABLE_ENTITY)).transpose()?;
            let made = create(objects, &place, &copied.iter().chain(&assigned).fold(merged(inherited, &normalize_dns_target(path, &call.body)), merged))?;
            let started = (*collection == "droplets").then(|| complete_action(objects));
            Ok(json_reply(StatusCode::CREATED, &json!({ (singular(collection)): made, "links": { "actions": started.as_slice() } })))
        }
        ("GET" | "PUT" | "PATCH", [.., collection, _]) if path.len() % 2 == 0 => {
            let held = if method == "GET" { objects.get(&place) } else { objects.edit(&place, &normalize_dns_target(path, &call.body)) };
            held.map(|held| found(&json!({ (singular(collection)): held }))).ok_or(StatusCode::NOT_FOUND)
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
            let next = (page * size < listed.len()).then(|| ("next".to_owned(), format!("https://api.digitalocean.com/v2/{place}?page={}{kept}", page + 1)));
            let pages = next.into_iter().collect::<Value>();
            let rows = Some(listed.iter().skip((page - 1) * size).take(size).collect_vec()).filter(|rows| *collection != "databases" || !rows.is_empty());
            Ok(found(&json!({ (*collection): rows, "links": { "pages": pages }, "meta": { "total": listed.len() } })))
        }
        ("DELETE", _) => objects.remove(&place).map(|_| reply(StatusCode::NO_CONTENT, "")).ok_or(StatusCode::NOT_FOUND),
        _ => Err(StatusCode::NOT_FOUND),
    }
}

fn connected(objects: &Objects, cluster: &str, pool: &Value) -> Value {
    let server = objects.get(&format!("databases/{cluster}")).or_else(|| objects.template("databases")).unwrap_or(&Value::Null);
    let connection = merged(at(server, "/connection").clone(), &json!({ "port": 25_061, "user": pool["user"], "database": pool["name"] }));
    merged(pool.clone(), &json!({ "connection": connection }))
}

fn act(objects: &mut Objects, kind: &str, id: &str, action: &Value) -> Answered<()> {
    let (place, droplet) = (format!("{kind}/{id}"), at(action, "/droplet_id"));
    let (held, server) = (objects.get(&place).ok_or(StatusCode::NOT_FOUND)?, format!("droplets/{droplet}"));
    let (is_off, is_reached, size) = (held["status"] == "off", objects.get(&server).is_some(), at(action, "/size"));
    let next = match (kind, text(action, "/type")) {
        _ if held["locked"] == true => None,
        ("droplets", "power_on") => Some(json!({ "status": "active" })),
        ("droplets", "power_off" | "shutdown") => Some(json!({ "status": "off" })),
        ("droplets", "resize") if is_off && size.is_string() => Some(json!({ "size_slug": size, "size": { "slug": size } })),
        ("droplets", "snapshot") => Some(json!({})),
        ("volumes", "resize") if action["size_gigabytes"].as_u64() >= held["size_gigabytes"].as_u64() => Some(json!({ "size_gigabytes": action["size_gigabytes"] })),
        ("volumes", "attach") if is_reached && array(held, "/droplet_ids").is_empty() => Some(json!({ "droplet_ids": [droplet] })),
        ("volumes", "detach") if array(held, "/droplet_ids").contains(droplet) => Some(json!({ "droplet_ids": [] })),
        ("reserved_ips" | "reserved_ipv6", "assign") if is_reached => Some(json!({ "droplet": { "id": droplet } })),
        ("reserved_ips" | "reserved_ipv6", "unassign") if !held["droplet"].is_null() => Some(json!({ "droplet": null })),
        _ => None,
    };
    objects.edit(&place, &next.ok_or(StatusCode::UNPROCESSABLE_ENTITY)?);
    if text(action, "/type") == "snapshot" {
        create(objects, "snapshots", &json!({ "name": at(action, "/name"), "resource_id": id, "resource_type": "droplet" }))?;
    }
    let attached = objects.values("volumes").filter(|volume| array(volume, "/droplet_ids").contains(droplet)).map(|volume| volume["id"].clone()).collect::<Value>();
    objects.edit(&server, &json!({ "volume_ids": attached }));
    Ok(())
}

fn normalize_dns_target(path: &[&str], stated: &Value) -> Value {
    let target = at(stated, "/data").as_str().filter(|_| text(stated, "/type") != "TXT" && text(stated, "/tag") != "iodef");
    let Some(name) = target.map(|value| value.trim_end_matches('.')) else { return stated.clone() };
    merged(stated.clone(), &json!({ "data": if path.get(1) == Some(&name) { "@" } else { name } }))
}

fn singular(collection: &str) -> &str { collection.strip_suffix('s').unwrap_or(collection) }

fn complete_action(objects: &mut Objects) -> Value {
    let id = objects.next_id();
    objects.create(&format!("actions/{id}"), &json!({}))
}

fn create(objects: &mut Objects, collection: &str, stated: &Value) -> Answered<Value> {
    let kind = collection.rsplit('/').next().unwrap_or_default();
    let is_taken = |(unique, field): &(&str, &str)| *unique == kind && objects.values(collection).any(|held| Some(&held[*field]) == stated.get(*field));
    (!UNIQUE.iter().any(is_taken)).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let (number, published) = (objects.next_id(), objects.template(kind).cloned().unwrap_or_default());
    let named = |(field, value): (&String, &Value)| {
        let is_slug = |place: &str| value.is_string() && at(&published, place).is_string();
        let (stated, repeated) = (if is_slug(&format!("/{field}/slug")) { json!({ "slug": value }) } else { value.clone() }, format!("{field}_slug"));
        iter::once((field.clone(), stated)).chain(is_slug(&format!("/{repeated}")).then(|| (repeated, value.clone())))
    };
    let stated = stated.as_object().into_iter().flatten().flat_map(named).collect::<Value>();
    let name = match kind {
        "domains" => text(&stated, "/name").to_owned(),
        "reserved_ips" => format!("203.0.113.{number}"),
        "reserved_ipv6" => format!("2409:40d0:f7:1017::{number:x}"),
        _ if at(&published, "/id").is_number() => number.to_string(),
        _ => Uuid::from_u128(number.into()).to_string(),
    };
    let place = format!("{collection}/{name}");
    let object = objects.create(&place, &stated);
    match kind {
        "domains" => {
            let servers = ["ns1", "ns2", "ns3"].map(|server| json!({ "data": format!("{server}.digitalocean.com") }));
            servers.into_iter().chain([json!({ "type": "SOA", "data": null })]).try_for_each(|record| create(objects, &format!("{place}/records"), &record).map(drop))?;
        }
        "vpcs" => drop(create(objects, &format!("{place}/subnets"), &json!({ "name": "default", "ip_range": at(&object, "/ip_range"), "region": at(&object, "/region"), "default": true }))?),
        _ => (),
    }
    Ok(object)
}

fn tags_of<'held>(objects: &'held mut Objects, named: &Value) -> Option<&'held mut Vec<Value>> {
    let collection = match text(named, "/resource_type") {
        "image" | "volume_snapshot" => "snapshots".to_owned(),
        kind => format!("{kind}s"),
    };
    objects.resources.get_mut(&format!("{collection}/{}", text(named, "/resource_id")))?["tags"].as_array_mut()
}
