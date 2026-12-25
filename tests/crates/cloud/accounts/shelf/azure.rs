use core::iter;

use http::header::{IF_MATCH, IF_NONE_MATCH, LOCATION};
use http::{HeaderValue, StatusCode};
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Call, Objects, at, json as answered, merged, text};
use crate::internet::{Reply, reply};

// --- [VALUES] --------------------------------------------------------------------------

const RECORD_SETS: usize = 100;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let address = path.join("/");
    let place = placed(&address);
    let is_in_dns = place.contains("/dnszones/");
    let missing = || answered(StatusCode::NOT_FOUND, &json!({ "error": { "code": "ResourceNotFound", "message": format!("The Resource {place} was not found.") } }));
    let is_viewed = call.asks("statusOnly") == Some("true") || call.asks("$expand") == Some("instanceView");
    let view = if is_viewed { json!({ "properties": { "instanceView": objects.published("instanceView") } }) } else { json!({}) };
    let holds = |holder: &Value| {
        let addresses = at(holder, "/properties/publicIpAddresses").as_array().into_iter().flatten();
        iter::once(at(holder, "/properties/natGateway")).chain(addresses).any(|held| placed(text(held, "/id")) == place)
    };
    match (method, path.as_slice()) {
        ("GET", [.., "capabilities"]) => answered(StatusCode::OK, &json!({ "value": [objects.published("capabilities")] })),
        ("GET", [.., "all"]) => {
            let zone = place.trim_end_matches("all");
            let (shown, next) = call.page("$skipToken", RECORD_SETS, objects.held.iter().filter(|(held, _)| held.starts_with(zone)).map(|(_, set)| set));
            let next = next.map(|first| format!("https://management.azure.com/{address}?api-version=2018-05-01&$skipToken={first}"));
            answered(StatusCode::OK, &json!({ "value": shown, "nextLink": next }))
        }
        ("GET", [owner @ .., kind]) if objects.publishes(kind) => {
            let owner = if let [subscriptions, id, "providers", _] = owner { format!("{subscriptions}/{id}/") } else { format!("{}/", owner.join("/")) };
            let (owner, kind) = (placed(&owner), kind.to_ascii_lowercase());
            let listed = objects.held.keys().filter(|held| held.starts_with(&owner) && held.split('/').nth_back(1) == Some(kind.as_str()));
            answered(StatusCode::OK, &json!({ "value": listed.filter_map(|held| Some(merged(whole(objects, held)?, &view))).collect_vec() }))
        }
        ("GET", _) => whole(objects, &place).map_or_else(missing, |held| answered(StatusCode::OK, &merged(held, &view))),
        _ if !is_current(objects.held.get(&place), call) => answered(StatusCode::PRECONDITION_FAILED, &json!({ "error": { "code": "PreconditionFailed", "message": "The condition was not met." } })),
        ("PUT", [.., kind, name]) => {
            let number = objects.number().to_string();
            let etag = format!("W/\"{number}\"");
            if let Some(held) = objects.held.get(&place) {
                let object = merged(call.body.clone(), &json!({ "id": held["id"], "name": held["name"], "type": held["type"], "etag": etag }));
                objects.hold(place, object.clone());
                return answered(StatusCode::OK, &object);
            }
            let identity = json!({
                "id": format!("/{address}"), "name": name, "type": format!("Microsoft.Network/{kind}"), "etag": etag,
                "properties": { "uniqueId": number, "resourceGuid": number, "vmId": number }
            });
            let object = merged(objects.like(kind, &call.body), &identity);
            let object = match *kind {
                "virtualMachines" => launched(objects, object),
                "dnsZones" => delegated(objects, &place, object),
                _ => object,
            };
            objects.hold(place, object.clone());
            let created = answered(StatusCode::CREATED, &object);
            if is_in_dns { created } else { followed(objects, created) }
        }
        ("PATCH", [owner @ .., "providers", "Microsoft.Resources", "tags", "default"]) => {
            let tags = json!({ "tags": at(&call.body, "/properties/tags") });
            objects.edit(&placed(&owner.join("/")), &tags).map_or_else(missing, |_| answered(StatusCode::OK, &call.body))
        }
        ("PATCH", _) => objects.edit(&place, &call.body).map_or_else(missing, |held| answered(StatusCode::OK, &held)),
        ("DELETE", _) if objects.held.values().any(holds) => answered(StatusCode::BAD_REQUEST, &json!({ "error": { "code": "InUse", "message": format!("Resource {place} is in use.") } })),
        ("DELETE", _) => match objects.remove(&place) {
            None => reply(StatusCode::NO_CONTENT, ""),
            Some(_) if is_in_dns => reply(StatusCode::OK, ""),
            Some(_) => followed(objects, reply(StatusCode::ACCEPTED, "")),
        },
        _ => missing(),
    }
}

fn placed(id: &str) -> String { id.trim_start_matches('/').to_ascii_lowercase() }

fn is_current(held: Option<&Value>, call: &Call) -> bool {
    let is_matched = |etag: &HeaderValue| held.is_none_or(|held| held["etag"].as_str() == etag.to_str().ok());
    !(held.is_some() && call.headers.contains_key(IF_NONE_MATCH)) && call.headers.get(IF_MATCH).is_none_or(is_matched)
}

fn followed(objects: &mut Objects, mut answer: Reply) -> Reply {
    let operation = format!("subscriptions/prod/providers/microsoft.compute/locations/westus/operations/{}", objects.number());
    answer.headers_mut().extend(HeaderValue::from_str(&format!("https://management.azure.com/{operation}")).map(|link| (LOCATION, link)));
    objects.hold(operation, json!({}));
    answer
}

fn whole(objects: &Objects, place: &str) -> Option<Value> {
    const REMOTE: &str = "/properties/remoteVirtualNetwork/id";
    let held = objects.held.get(place)?;
    let list = |kind: &str| objects.rows(&format!("{place}/{kind}")).map(|(child, _)| whole(objects, child)).collect_vec();
    let users = |field: &str| {
        let pointer = format!("/properties/{field}/id");
        objects.held.values().filter(|user| placed(text(user, &pointer)) == place).map(|user| json!({ "id": user["id"] })).collect_vec()
    };
    let properties = match place.split('/').nth_back(1)? {
        "virtualnetworks" => json!({ "subnets": list("subnets"), "virtualNetworkPeerings": list("virtualnetworkpeerings") }),
        "networksecuritygroups" => json!({ "subnets": users("networkSecurityGroup") }),
        "routetables" => {
            let routes = at(held, "/properties/routes").as_array().into_iter().flatten().map(|route| {
                let id = format!("{}/routes/{}", text(held, "/id"), text(route, "/name"));
                merged(route.clone(), &json!({ "id": id, "properties": { "provisioningState": "Succeeded" } }))
            });
            json!({ "routes": routes.collect_vec(), "subnets": users("routeTable") })
        }
        "virtualnetworkpeerings" => {
            let returning = format!("{}/virtualnetworkpeerings", placed(text(held, REMOTE)));
            let is_connected = objects.within(&returning).any(|back| place.starts_with(&format!("{}/virtualnetworkpeerings/", placed(text(back, REMOTE)))));
            json!({ "peeringState": if is_connected { "Connected" } else { "Initiated" } })
        }
        _ => return Some(held.clone()),
    };
    Some(merged(held.clone(), &json!({ "properties": properties })))
}

fn delegated(objects: &mut Objects, place: &str, zone: Value) -> Value {
    let servers = at(&zone, "/properties/nameServers").as_array().into_iter().flatten().map(|server| json!({ "nsdname": server })).collect_vec();
    for (kind, properties) in [("NS", json!({ "TTL": 172_800, "NSRecords": servers })), ("SOA", json!({ "TTL": 3_600 }))] {
        let id = format!("{}/{kind}/@", text(&zone, "/id"));
        objects
            .hold(placed(&format!("{place}/{kind}/@")), json!({ "id": id, "name": "@", "type": format!("Microsoft.Network/dnsZones/{kind}"), "etag": at(&zone, "/etag"), "properties": properties }));
    }
    zone
}

fn launched(objects: &mut Objects, machine: Value) -> Value {
    let (id, location) = (text(&machine, "/id"), at(&machine, "/location"));
    let (group, _) = id.split_once("/Microsoft.Compute/").unwrap_or_default();
    let disk = format!("{group}/Microsoft.Compute/disks/{}", text(&machine, "/properties/storageProfile/osDisk/name"));
    objects.stock("disks", &placed(&disk), &json!({ "id": disk, "managedBy": id, "location": location, "properties": { "uniqueId": disk } }));
    let interfaces = at(&machine, "/properties/networkProfile/networkInterfaceConfigurations").as_array().into_iter().flatten().map(|wanted| {
        let interface = format!("{group}/Microsoft.Network/networkInterfaces/{}", text(wanted, "/name"));
        objects.hold(placed(&interface), json!({ "id": interface, "tags": wanted["tags"], "location": location, "properties": { "virtualMachine": { "id": id } } }));
        json!({ "id": interface, "properties": { "primary": true, "deleteOption": at(wanted, "/properties/deleteOption") } })
    });
    let started = json!({ "properties": { "networkProfile": { "networkInterfaces": interfaces.collect_vec() }, "storageProfile": { "osDisk": { "managedDisk": { "id": disk } } } } });
    merged(machine, &started)
}
