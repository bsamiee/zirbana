use http::StatusCode;
use itertools::Itertools;
use serde_json::{Map, Value, json};

use super::{Call, Objects, at, json as answered, merged};
use crate::internet::{Reply, reply};

// --- [VALUES] --------------------------------------------------------------------------

const RECORD_SETS: usize = 100;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, stated) = call.route();
    let path = identified(objects, &stated);
    let path = path.iter().map(String::as_str).collect_vec();
    let place = path.iter().join("/");
    let done = |name: &str| answered(StatusCode::OK, &json!({ "name": format!("operation-{name}"), "status": "DONE" }));
    if call.asks("requestId").is_some_and(|request| objects.requests.contains(request)) {
        return done("repeated");
    }
    let answer = performed(objects, call, (method, &path, &place), done);
    objects.requests.extend(call.asks("requestId").filter(|_| answer.status().is_success()).map(str::to_owned));
    answer
}

fn identified(objects: &Objects, path: &[&str]) -> Vec<String> {
    let named = |(at, part): (usize, &&str)| {
        let zones = path.get(..at).filter(|before| before.ends_with(&["managedZones"])).map(|before| before.iter().join("/"));
        let zone = zones.and_then(|zones| objects.within(&zones).find(|zone| zone["id"] == *part)?["name"].as_str().map(str::to_owned));
        zone.unwrap_or_else(|| (*part).to_owned())
    };
    path.iter().enumerate().map(named).collect()
}

fn performed(objects: &mut Objects, call: &Call, (method, path, place): (&str, &[&str], &str), done: impl Fn(&str) -> Reply) -> Reply {
    let failed = |status: StatusCode| answered(status, &json!({ "error": { "code": status.as_u16(), "message": format!("The resource '{place}'") } }));
    match (method, path) {
        ("GET", ["compute", "v1", "projects", project, "aggregated", collection]) => {
            let prefix = format!("compute/v1/projects/{project}/");
            let placed = objects.held.iter().filter_map(|(held, object)| Some((held.strip_prefix(&prefix)?, object)));
            let placed = placed.filter_map(|(held, object)| held.split_once(&format!("/{collection}/")).map(|(scope, _)| (scope.to_owned(), object)));
            let scopes = placed.into_group_map().into_iter().map(|(scope, held)| (scope, json!({ (*collection): held }))).collect::<Map<_, _>>();
            answered(StatusCode::OK, &json!({ "items": scopes }))
        }
        ("GET", [.., "machineTypes", _]) => answered(StatusCode::OK, &objects.published("machineTypes")),
        ("GET", [zone @ .., "rrsets"]) => {
            let sets = objects.within(&format!("{}/rrsets", zone.iter().join("/"))).filter(|set| call.asks("name").is_none_or(|name| set["name"] == name)).collect_vec();
            let first = call.asks("pageToken").and_then(|token| token.parse().ok()).unwrap_or(0_usize);
            let next = if first + RECORD_SETS < sets.len() { json!({ "nextPageToken": (first + RECORD_SETS).to_string() }) } else { json!({}) };
            answered(StatusCode::OK, &merged(json!({ "rrsets": sets.into_iter().skip(first).take(RECORD_SETS).collect_vec() }), &next))
        }
        ("GET", [.., "changes", change]) => answered(StatusCode::OK, &json!({ "id": change, "status": "done" })),
        ("POST", [zone @ .., "changes"]) => {
            let row = |set: &Value| format!("{}/rrsets/{} {}", zone.iter().join("/"), set["name"].as_str().unwrap_or_default(), set["type"].as_str().unwrap_or_default());
            let [deletions, additions] = ["deletions", "additions"].map(|field| at(&call.body, &format!("/{field}")).as_array().cloned().unwrap_or_default());
            let is_held = |set: &Value| objects.held.get(&row(set)).is_some_and(|held| held["ttl"] == set["ttl"] && held["rrdatas"] == set["rrdatas"]);
            if !deletions.iter().all(is_held) {
                return failed(StatusCode::PRECONDITION_FAILED);
            }
            deletions.iter().for_each(|set| drop(objects.remove(&row(set))));
            if additions.iter().any(|set| objects.held.contains_key(&row(set))) {
                deletions.into_iter().for_each(|set| objects.hold(row(&set), set));
                return failed(StatusCode::CONFLICT);
            }
            additions.into_iter().for_each(|set| objects.hold(row(&set), set));
            answered(StatusCode::OK, &json!({ "id": objects.number().to_string(), "status": "pending" }))
        }
        ("GET", [.., "managedZones"]) => {
            let zones = objects.within(place).filter(|zone| call.asks("dnsName").is_none_or(|name| zone["dnsName"] == name));
            answered(StatusCode::OK, &json!({ "managedZones": zones.collect_vec() }))
        }
        ("GET", [.., "networks" | "firewalls" | "routes" | "images" | "snapshots" | "instances"]) => {
            let listed = objects.held.keys().filter(|held| held.rsplit_once('/').is_some_and(|(parent, _)| parent == place));
            answered(StatusCode::OK, &json!({ "items": listed.map(|held| peered(objects, held)).collect_vec() }))
        }
        ("GET", ["v1", .., "backups"]) => {
            let copies = objects.within(place).filter(|copy| call.asks("filter").is_some_and(|filter| filter == format!("instance={}", copy["instance"])));
            answered(StatusCode::OK, &json!({ "backups": copies.collect_vec() }))
        }
        ("GET", _) => peered(objects, place).map_or_else(|| failed(StatusCode::NOT_FOUND), |held| answered(StatusCode::OK, &held)),
        ("POST", [owner @ .., "setLabels"]) => objects.edit(&owner.iter().join("/"), &json!({ "labels": at(&call.body, "/labels") })).map_or_else(|| failed(StatusCode::NOT_FOUND), |_| done("labels")),
        ("POST", [owner @ .., action @ ("addPeering" | "removePeering")]) => {
            let owner = owner.iter().join("/");
            let held = objects.held.get(&owner).and_then(|network| network["peerings"].as_array()).cloned().unwrap_or_default();
            if held.iter().any(|peering| *action == "addPeering" && peering["name"] == *at(&call.body, "/networkPeering/name")) {
                return failed(StatusCode::CONFLICT);
            }
            let kept = held.into_iter().filter(|peering| peering["name"] != *at(&call.body, "/name"));
            let added = (*action == "addPeering").then(|| at(&call.body, "/networkPeering").clone());
            objects.edit(&owner, &json!({ "peerings": kept.chain(added).collect_vec() })).map_or_else(|| failed(StatusCode::NOT_FOUND), |_| done("peering"))
        }
        ("POST", [server @ .., "restoreBackup"]) => {
            objects.hold(server.iter().join("/"), objects.like("instances", at(&call.body, "/restoreInstanceSettings")));
            done("restore")
        }
        ("POST", [.., collection]) => {
            let name = at(&call.body, "/name").as_str().unwrap_or_default();
            let held = format!("{place}/{name}");
            if objects.held.contains_key(&held) {
                return failed(StatusCode::CONFLICT);
            }
            let object = merged(objects.like(collection, &call.body), &identity(objects.number(), &held, path));
            objects.hold(&held, object.clone());
            if *collection != "managedZones" {
                return done(name);
            }
            let authority = json!(["ns-cloud-a1.googledomains.com. cloud-dns-hostmaster.google.com. 1 21600 3600 259200 300"]);
            for (kind, data) in [("NS", at(&object, "/nameServers")), ("SOA", &authority)] {
                let set = json!({ "name": at(&object, "/dnsName"), "type": kind, "ttl": 21_600, "rrdatas": data });
                objects.hold(format!("{held}/rrsets/{} {kind}", at(&object, "/dnsName").as_str().unwrap_or_default()), set);
            }
            answered(StatusCode::OK, &object)
        }
        ("PUT", _) => {
            drop(objects.edit(place, &json!({ "settings": null })));
            objects.edit(place, &call.body).map_or_else(|| failed(StatusCode::NOT_FOUND), |_| done("update"))
        }
        ("PATCH", _) => objects.edit(place, &call.body).map_or_else(|| failed(StatusCode::NOT_FOUND), |_| done("patch")),
        ("DELETE", ["v1", "projects", project, "instances", name]) if call.asks("enableFinalBackup") == Some("true") => objects.remove(place).map_or_else(
            || failed(StatusCode::NOT_FOUND),
            |removed| {
                let copy = format!("projects/{project}/backups/{}", objects.number());
                objects.hold(format!("v1/{copy}"), json!({ "name": copy, "instance": name, "databaseVersion": removed.get("databaseVersion"), "state": "SUCCESSFUL" }));
                done(name)
            },
        ),
        ("DELETE", [.., collection, name]) if objects.remove(place).is_some() =>
            if *collection == "managedZones" {
                reply(StatusCode::NO_CONTENT, "")
            } else {
                done(name)
            },
        _ => failed(StatusCode::NOT_FOUND),
    }
}

fn peered(objects: &Objects, place: &str) -> Option<Value> {
    let mut held = objects.held.get(place)?.clone();
    for peering in held.get_mut("peerings").and_then(Value::as_array_mut).into_iter().flatten() {
        let remote = objects.held.get(&format!("compute/v1/{}", peering["network"].as_str().unwrap_or_default()));
        let mut returning = remote.and_then(|remote| remote["peerings"].as_array()).into_iter().flatten().filter_map(|back| back["network"].as_str());
        let state = if returning.any(|network| place.ends_with(network)) { "ACTIVE" } else { "INACTIVE" };
        *peering = merged(peering.clone(), &json!({ "state": state }));
    }
    Some(held)
}

fn identity(number: u64, place: &str, path: &[&str]) -> Value {
    let scope = match path {
        [.., "zones", zone, _] => json!({ "zone": format!("zones/{zone}") }),
        [.., "regions", region, _] => json!({ "region": format!("regions/{region}") }),
        _ => json!({}),
    };
    merged(scope, &json!({ "id": number.to_string(), "selfLink": format!("https://www.googleapis.com/{place}"), "disks": booted(path) }))
}

fn booted(path: &[&str]) -> Value {
    match path {
        [.., "projects", project, "zones", zone, "instances"] =>
            json!([{ "boot": true, "autoDelete": false, "deviceName": "boot", "source": format!("projects/{project}/zones/{zone}/disks/boot"), "type": "PERSISTENT" }]),
        _ => Value::Null,
    }
}
