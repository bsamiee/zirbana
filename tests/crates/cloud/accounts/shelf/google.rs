use http::StatusCode;
use itertools::Itertools;
use serde_json::{Map, Value, json};

use super::{Call, Objects, at, json as answered, merged, text};
use crate::internet::Reply;

// --- [VALUES] --------------------------------------------------------------------------

const RECORD_SETS: usize = 100;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, stated) = call.route();
    let path = named(objects, &stated);
    let path = path.iter().map(String::as_str).collect_vec();
    let place = path.join("/");
    let request = call.asks("requestId").map(|request| format!("requests/{request}"));
    if let Some(running) = request.as_ref().and_then(|request| objects.held.get(request)) {
        return answered(StatusCode::OK, running);
    }
    let done = if method == "GET" { read(objects, call, &path, &place).ok_or(StatusCode::NOT_FOUND) } else { written(objects, call, (method, &path, &place)) };
    match done {
        Err(status) => answered(status, &json!({ "error": { "code": status.as_u16(), "message": format!("The resource '{place}'") } })),
        Ok(Value::Null) => {
            let name = format!("operation-{}", objects.number());
            let scope = path.iter().take_while(|part| !objects.publishes(part)).join("/");
            objects.hold(format!("{scope}/operations/{name}"), json!({ "name": name, "status": "DONE" }));
            let running = json!({ "name": name, "status": "RUNNING" });
            request.into_iter().for_each(|request| objects.hold(request, running.clone()));
            answered(StatusCode::OK, &running)
        }
        Ok(answer) => answered(StatusCode::OK, &answer),
    }
}

fn named(objects: &Objects, path: &[&str]) -> Vec<String> {
    let name = |(place, part): (usize, &&str)| {
        let zones = path.get(..place).filter(|before| before.ends_with(&["managedZones"])).map(|before| before.join("/"));
        let zone = zones.and_then(|zones| objects.within(&zones).find(|zone| zone["id"] == *part));
        zone.map_or(*part, |zone| text(zone, "/name")).to_owned()
    };
    path.iter().enumerate().map(name).collect()
}

fn read(objects: &Objects, call: &Call, path: &[&str], place: &str) -> Option<Value> {
    match path {
        ["compute", "v1", "projects", project, "aggregated", collection] => {
            let (prefix, collection) = (format!("compute/v1/projects/{project}/"), format!("/{collection}/"));
            let placed = objects.held.keys().filter_map(|held| Some((held.strip_prefix(&prefix)?.split_once(&collection)?.0.to_owned(), whole(objects, held))));
            let scopes = placed.into_group_map().into_iter().map(|(scope, held)| (scope, json!({ (collection.trim_matches('/')): held })));
            Some(json!({ "items": scopes.collect::<Map<_, _>>() }))
        }
        [.., "machineTypes", _] => Some(objects.published("machineTypes")),
        [.., "rrsets"] => {
            let (shown, next) = call.page("pageToken", RECORD_SETS, objects.within(place).filter(|set| call.asks("name").is_none_or(|name| set["name"] == name)));
            let next = next.map_or_else(|| json!({}), |first| json!({ "nextPageToken": first.to_string() }));
            Some(merged(next, &json!({ "rrsets": shown })))
        }
        [.., "managedZones"] => {
            let zones = objects.within(place).filter(|zone| call.asks("dnsName").is_none_or(|name| zone["dnsName"] == name));
            Some(json!({ "managedZones": zones.collect_vec() }))
        }
        ["v1", .., "backups"] => {
            let copies = objects.within(place).filter(|copy| call.asks("filter").is_some_and(|filter| filter == format!("instance={}", copy["instance"])));
            Some(json!({ "backups": copies.collect_vec() }))
        }
        [server @ .., "getLatestRecoveryTime"] => {
            let is_held = objects.held.contains_key(&server.join("/"));
            is_held.then(|| json!({ "earliestRecoveryTime": "2026-12-20T00:00:00Z", "latestRecoveryTime": "2026-12-24T12:00:00Z" }))
        }
        [.., collection] if objects.publishes(collection) => Some(json!({ "items": objects.rows(place).map(|(held, _)| whole(objects, held)).collect_vec() })),
        _ => whole(objects, place),
    }
}

fn written(objects: &mut Objects, call: &Call, (method, path, place): (&str, &[&str], &str)) -> Result<Value, StatusCode> {
    match (method, path) {
        ("POST", [zone @ .., "changes"]) => {
            let row = |set: &Value| format!("{}/rrsets/{} {}", zone.join("/"), text(set, "/name").replace('/', "%2F"), text(set, "/type"));
            let [deletions, additions] = ["/deletions", "/additions"].map(|field| at(&call.body, field).as_array().cloned().unwrap_or_default());
            let is_held = |set: &Value| objects.held.get(&row(set)).is_some_and(|held| held["ttl"] == set["ttl"] && held["rrdatas"] == set["rrdatas"]);
            if !deletions.iter().all(is_held) {
                return Err(StatusCode::PRECONDITION_FAILED);
            }
            let left = deletions.iter().map(row).collect_vec();
            if additions.iter().map(row).any(|set| objects.held.contains_key(&set) && !left.contains(&set)) {
                return Err(StatusCode::CONFLICT);
            }
            left.iter().for_each(|set| drop(objects.remove(set)));
            additions.into_iter().for_each(|set| objects.hold(row(&set), set));
            let id = objects.number().to_string();
            objects.hold(format!("{place}/{id}"), json!({ "id": id, "status": "done" }));
            Ok(json!({ "id": id, "status": "pending" }))
        }
        ("POST", [owner @ .., "setLabels"]) => edited(objects, &owner.join("/"), &json!({ "labels": at(&call.body, "/labels") })),
        ("POST", [disk @ .., "resize"]) => edited(objects, &disk.join("/"), &json!({ "sizeGb": at(&call.body, "/sizeGb") })),
        ("POST", [owner @ .., "addPeering" | "removePeering"]) => {
            let (owner, added, name) = (owner.join("/"), at(&call.body, "/networkPeering"), at(&call.body, "/name"));
            let held = objects.held.get(&owner).and_then(|network| network["peerings"].as_array()).cloned().unwrap_or_default();
            if held.iter().any(|peering| peering["name"] == added["name"]) {
                return Err(StatusCode::CONFLICT);
            }
            let kept = held.into_iter().filter(|peering| peering["name"] != *name).chain((!added.is_null()).then(|| added.clone()));
            edited(objects, &owner, &json!({ "peerings": kept.collect_vec() }))
        }
        ("POST", [server @ .., "restoreBackup"]) => {
            objects.hold(server.join("/"), objects.like("instances", at(&call.body, "/restoreInstanceSettings")));
            Ok(Value::Null)
        }
        ("POST", [servers @ .., source, "clone"]) => {
            let (servers, name) = (servers.join("/"), text(&call.body, "/cloneContext/destinationInstanceName"));
            let (held, source) = (format!("{servers}/{name}"), objects.held.get(&format!("{servers}/{source}")).cloned().ok_or(StatusCode::NOT_FOUND)?);
            if objects.held.contains_key(&held) {
                return Err(StatusCode::CONFLICT);
            }
            objects.hold(held, merged(source, &json!({ "name": name })));
            Ok(Value::Null)
        }
        ("POST", [.., collection]) => {
            let held = format!("{place}/{}", text(&call.body, "/name"));
            if objects.held.contains_key(&held) {
                return Err(StatusCode::CONFLICT);
            }
            let booted = if let [.., "projects", project, "zones", zone, "instances"] = path {
                json!([{ "boot": true, "autoDelete": false, "deviceName": "boot", "source": format!("projects/{project}/zones/{zone}/disks/boot") }])
            } else {
                Value::Null
            };
            let range = if text(&call.body, "/ipVersion") == "IPV6" { json!({ "address": "2600:1900:4000:7:0:1:0:0", "prefixLength": 96 }) } else { json!({}) };
            let object = merged(merged(objects.like(collection, &call.body), &range), &json!({ "id": objects.number().to_string(), "disks": booted }));
            objects.hold(&held, object.clone());
            if *collection != "managedZones" {
                return Ok(Value::Null);
            }
            let authority = json!(["ns-cloud-a1.googledomains.com. cloud-dns-hostmaster.google.com. 1 21600 3600 259200 300"]);
            for (kind, data) in [("NS", at(&object, "/nameServers")), ("SOA", &authority)] {
                let set = json!({ "name": at(&object, "/dnsName"), "type": kind, "ttl": 21_600, "rrdatas": data });
                objects.hold(format!("{held}/rrsets/{} {kind}", text(&object, "/dnsName")), set);
            }
            Ok(object)
        }
        ("PUT", _) => {
            drop(objects.edit(place, &json!({ "settings": null })));
            edited(objects, place, &call.body)
        }
        ("PATCH", [owner @ .., "updateNetworkInterface"]) => {
            let owner = owner.join("/");
            let mut interfaces = at(objects.held.get(&owner).ok_or(StatusCode::NOT_FOUND)?, "/networkInterfaces").clone();
            let interface = interfaces.as_array_mut().into_iter().flatten().find(|held| call.asks("networkInterface") == held["name"].as_str()).ok_or(StatusCode::NOT_FOUND)?;
            if interface["fingerprint"] != *at(&call.body, "/fingerprint") {
                return Err(StatusCode::PRECONDITION_FAILED);
            }
            let left = if text(&call.body, "/stackType") == "IPV4_ONLY" { json!({ "ipv6AccessConfigs": [] }) } else { json!({}) };
            let next = json!({ "fingerprint": format!("{:08}", objects.number()) });
            *interface = merged(merged(merged(interface.take(), &call.body), &left), &next);
            edited(objects, &owner, &json!({ "networkInterfaces": interfaces }))
        }
        ("PATCH", _) => edited(objects, place, &call.body),
        ("DELETE", ["v1", "projects", project, "instances", name]) if call.asks("enableFinalBackup") == Some("true") => {
            let removed = objects.remove(place).ok_or(StatusCode::NOT_FOUND)?;
            let copies = format!("projects/{project}/backups");
            let copy = format!("{copies}/{}", objects.within(&format!("v1/{copies}")).count() + 1);
            objects.hold(format!("v1/{copy}"), json!({ "name": copy, "instance": name, "databaseVersion": at(&removed, "/databaseVersion"), "state": "SUCCESSFUL" }));
            Ok(Value::Null)
        }
        ("DELETE", _) => objects.remove(place).map(|_| Value::Null).ok_or(StatusCode::NOT_FOUND),
        _ => Err(StatusCode::NOT_FOUND),
    }
}

fn edited(objects: &mut Objects, place: &str, stated: &Value) -> Result<Value, StatusCode> { objects.edit(place, stated).map(|_| Value::Null).ok_or(StatusCode::NOT_FOUND) }

fn whole(objects: &Objects, place: &str) -> Option<Value> {
    let held = objects.held.get(place)?;
    let scope = match place.split('/').collect_vec()[..] {
        [.., "zones", zone, _, _] => json!({ "zone": format!("zones/{zone}") }),
        [.., "regions", region, _, _] => json!({ "region": format!("regions/{region}") }),
        _ => json!({}),
    };
    let peerings = held["peerings"].as_array().into_iter().flatten().map(|peering| {
        let remote = objects.held.get(&format!("compute/v1/{}", text(peering, "/network"))).and_then(|remote| remote["peerings"].as_array());
        let is_returned = remote.into_iter().flatten().any(|back| place.ends_with(text(back, "/network")));
        merged(peering.clone(), &json!({ "state": if is_returned { "ACTIVE" } else { "INACTIVE" } }))
    });
    let holds = |instance: &Value| at(instance, "/networkInterfaces").as_array().into_iter().flatten().any(|interface| at(interface, "/ipv6AccessConfigs/0/externalIpv6") == at(held, "/address"));
    let users = objects.held.iter().filter(|(path, instance)| text(held, "/ipVersion") == "IPV6" && path.contains("/instances/") && holds(instance));
    let scope = merged(scope, &json!({ "users": users.map(|(path, _)| format!("https://www.googleapis.com/{path}")).collect_vec() }));
    Some(merged(merged(held.clone(), &scope), &json!({ "selfLink": format!("https://www.googleapis.com/{place}"), "peerings": peerings.collect_vec() })))
}
