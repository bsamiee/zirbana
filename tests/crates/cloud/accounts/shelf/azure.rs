use http::header::{IF_MATCH, IF_NONE_MATCH};
use http::{HeaderValue, StatusCode};
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Call, Objects, at, json as answered, merged};
use crate::internet::{Reply, reply};

// --- [VALUES] --------------------------------------------------------------------------

const RECORD_SETS: usize = 100;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let place = path.iter().join("/").to_ascii_lowercase();
    let missing = || answered(StatusCode::NOT_FOUND, &json!({ "error": { "code": "ResourceNotFound", "message": format!("The Resource {place} was not found.") } }));
    let is_viewed = call.asks("statusOnly") == Some("true") || call.asks("$expand") == Some("instanceView");
    let view = if is_viewed { json!({ "properties": { "instanceView": objects.published("instanceView") } }) } else { json!({}) };
    match (method, path.as_slice()) {
        ("GET", ["subscriptions", _, "providers", _, kind]) => {
            let listed = objects.held.iter().filter(|(held, _)| held.split('/').nth_back(1) == Some(kind.to_ascii_lowercase().as_str()));
            answered(StatusCode::OK, &json!({ "value": listed.filter_map(|(held, _)| Some(merged(whole(objects, held)?, &view))).collect_vec() }))
        }
        ("GET", [.., "capabilities"]) => answered(StatusCode::OK, &json!({ "value": [objects.published("capabilities")] })),
        ("GET", [.., "firewallRules"]) => answered(StatusCode::OK, &json!({ "value": objects.within(&place).collect_vec() })),
        ("GET", [zone @ .., "all"]) => {
            let zone = format!("{}/", zone.iter().join("/").to_ascii_lowercase());
            let sets = objects.held.iter().filter(|(held, _)| held.starts_with(&zone)).map(|(_, set)| set).collect_vec();
            let first = call.asks("$skipToken").and_then(|token| token.parse().ok()).unwrap_or(0_usize);
            let next = (first + RECORD_SETS < sets.len()).then(|| format!("https://management.azure.com/{}?api-version=2018-05-01&$skipToken={}", path.iter().join("/"), first + RECORD_SETS));
            answered(StatusCode::OK, &json!({ "value": sets.into_iter().skip(first).take(RECORD_SETS).collect_vec(), "nextLink": next }))
        }
        ("GET", _) => whole(objects, &place).map_or_else(missing, |held| answered(StatusCode::OK, &merged(held, &view))),
        _ if !is_current(objects.held.get(&place), call) => answered(StatusCode::PRECONDITION_FAILED, &json!({ "error": { "code": "PreconditionFailed", "message": "The condition was not met." } })),
        ("PUT", [.., kind, name]) => {
            let number = objects.number();
            if let Some(held) = objects.held.get(&place) {
                let object = merged(call.body.clone(), &json!({ "id": held["id"], "name": held["name"], "type": held["type"], "etag": format!("W/\"{number}\"") }));
                objects.hold(place, object.clone());
                return answered(StatusCode::OK, &object);
            }
            let identity = json!({
                "id": format!("/{}", path.iter().join("/")), "name": name, "type": format!("Microsoft.Network/{kind}"), "etag": format!("W/\"{number}\""),
                "properties": { "uniqueId": number.to_string(), "resourceGuid": number.to_string(), "vmId": number.to_string() }
            });
            let object = merged(objects.like(kind, &call.body), &if kind.eq_ignore_ascii_case("virtualMachines") { merged(identity, &launched(objects, &path, &call.body)) } else { identity });
            if kind.eq_ignore_ascii_case("dnsZones") {
                delegated(objects, &place, &object);
            }
            objects.hold(place, object.clone());
            answered(StatusCode::CREATED, &object)
        }
        ("PATCH", [owner @ .., "providers", "Microsoft.Resources", "tags", "default"]) => {
            let tags = json!({ "tags": at(&call.body, "/properties/tags") });
            objects.edit(&owner.iter().join("/").to_ascii_lowercase(), &tags).map_or_else(missing, |_| answered(StatusCode::OK, &call.body))
        }
        ("PATCH", _) => objects.edit(&place, &call.body).map_or_else(missing, |held| answered(StatusCode::OK, &held)),
        ("DELETE", _) if objects.remove(&place).is_some() => reply(StatusCode::OK, ""),
        _ => missing(),
    }
}

fn is_current(held: Option<&Value>, call: &Call) -> bool {
    let is_matched = |etag: &HeaderValue| held.is_none_or(|held| held["etag"].as_str() == etag.to_str().ok());
    !(held.is_some() && call.headers.contains_key(IF_NONE_MATCH)) && call.headers.get(IF_MATCH).is_none_or(is_matched)
}

fn whole(objects: &Objects, place: &str) -> Option<Value> {
    let held = objects.held.get(place)?.clone();
    let list = |kind: &str| {
        let collection = format!("{place}/{kind}");
        objects.held.keys().filter(|path| path.rsplit_once('/').is_some_and(|(parent, _)| parent == collection)).map(|child| whole(objects, child)).collect_vec()
    };
    let users = |field: &str| {
        let is_user = |subnet: &&Value| at(subnet, &format!("/properties/{field}/id")).as_str().is_some_and(|id| id.trim_start_matches('/').eq_ignore_ascii_case(place));
        objects.held.values().filter(is_user).map(|subnet| json!({ "id": subnet["id"] })).collect_vec()
    };
    let properties = match place.split('/').nth_back(1)? {
        "virtualnetworks" => json!({ "subnets": list("subnets"), "virtualNetworkPeerings": list("virtualnetworkpeerings") }),
        "networksecuritygroups" => json!({ "subnets": users("networkSecurityGroup") }),
        "routetables" => json!({ "subnets": users("routeTable") }),
        "virtualnetworkpeerings" => {
            let network = place.split("/virtualnetworkpeerings/").next()?;
            let remote = at(&held, "/properties/remoteVirtualNetwork/id").as_str()?.trim_start_matches('/').to_ascii_lowercase();
            let returning = format!("{remote}/virtualnetworkpeerings");
            let mut returning = objects.within(&returning).filter_map(|peering| at(peering, "/properties/remoteVirtualNetwork/id").as_str());
            json!({ "peeringState": if returning.any(|id| id.trim_start_matches('/').eq_ignore_ascii_case(network)) { "Connected" } else { "Initiated" } })
        }
        _ => json!({}),
    };
    Some(merged(held, &json!({ "properties": properties })))
}

fn delegated(objects: &mut Objects, place: &str, zone: &Value) {
    let servers = at(zone, "/properties/nameServers").as_array().into_iter().flatten().map(|server| json!({ "nsdname": server })).collect_vec();
    let authority = json!({
        "host": at(zone, "/properties/nameServers/0"), "email": "azuredns-hostmaster.microsoft.com", "serialNumber": 1,
        "refreshTime": 3_600, "retryTime": 300, "expireTime": 2_419_200, "minimumTTL": 300
    });
    for (kind, properties) in [("NS", json!({ "TTL": 172_800, "NSRecords": servers })), ("SOA", json!({ "TTL": 3_600, "SOARecord": authority }))] {
        let id = format!("{}/{kind}/@", zone["id"].as_str().unwrap_or_default());
        let set = json!({ "id": id, "name": "@", "type": format!("Microsoft.Network/dnsZones/{kind}"), "etag": zone["etag"], "properties": properties });
        objects.hold(format!("{place}/{}/@", kind.to_ascii_lowercase()), set);
    }
}

fn launched(objects: &mut Objects, machine: &[&str], body: &Value) -> Value {
    let group = machine.iter().take(4).join("/");
    let owner = format!("/{}", machine.iter().join("/"));
    let settings = &body["properties"];
    let disk = format!("/{group}/providers/Microsoft.Compute/disks/{}", at(settings, "/storageProfile/osDisk/name").as_str().unwrap_or_default());
    let boot = objects.like("disks", &json!({ "id": disk, "etag": "1", "managedBy": owner, "location": body["location"], "properties": { "uniqueId": disk } }));
    objects.hold(disk.trim_start_matches('/').to_ascii_lowercase(), boot);
    let interfaces = at(settings, "/networkProfile/networkInterfaceConfigurations").as_array().into_iter().flatten().map(|wanted| {
        let id = format!("/{group}/providers/Microsoft.Network/networkInterfaces/{}", wanted["name"].as_str().unwrap_or_default());
        objects.hold(id.trim_start_matches('/').to_ascii_lowercase(), json!({ "id": id, "tags": wanted["tags"], "location": body["location"], "properties": { "virtualMachine": { "id": owner } } }));
        json!({ "id": id, "properties": { "primary": true, "deleteOption": at(wanted, "/properties/deleteOption") } })
    });
    json!({ "properties": { "networkProfile": { "networkInterfaces": interfaces.collect_vec() }, "storageProfile": { "osDisk": { "managedDisk": { "id": disk } } } } })
}
