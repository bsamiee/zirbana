use core::iter;

use http::header::{IF_MATCH, IF_NONE_MATCH, LOCATION};
use http::{HeaderValue, Method, StatusCode};
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Call, Objects, array, at, json_reply, merged, page, text};
use crate::proxy::{Reply, reply};

// --- [VALUES] --------------------------------------------------------------------------

const RECORD_SETS: usize = 100;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Objects {
    pub fn publish_meter(&mut self, stated: &Value, unit: &str, tiers: &[(f64, f64)]) {
        let named = merged(json!({ "skuName": stated["meterName"], "skuId": stated["productName"], "meterId": stated["meterName"] }), stated);
        for (start, price) in tiers {
            let number = self.next_id();
            self.stock("meters", &format!("meters/{number:08}"), &merged(named.clone(), &json!({ "unitOfMeasure": unit, "tierMinimumUnits": start, "retailPrice": price })));
        }
    }
}

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let answered = respond(objects, call);
    let is_database = resource_key(&call.path.join("/")).rsplit_once("providers/").is_some_and(|(_, resource)| resource.starts_with("microsoft.dbforpostgresql/flexibleservers/"));
    let is_change = matches!(call.method, Method::PUT | Method::PATCH | Method::POST) && answered.status().is_success();
    if is_database && is_change { with_operation(objects, reply(StatusCode::ACCEPTED, "")) } else { answered }
}

fn respond(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let address = path.join("/");
    let place = resource_key(&address);
    let is_in_dns = place.contains("/dnszones/");
    let missing = || json_reply(StatusCode::NOT_FOUND, &json!({ "error": { "code": "ResourceNotFound", "message": format!("The Resource {place} was not found.") } }));
    let is_viewed = call.parameter("statusOnly") == Some("true") || call.parameter("$expand") == Some("instanceView");
    let view = if is_viewed { json!({ "properties": { "instanceView": objects.template("instanceView") } }) } else { json!({}) };
    let holds = |holder: &Value| {
        let addresses = array(holder, "/properties/publicIpAddresses").iter();
        iter::once(at(holder, "/properties/natGateway")).chain(addresses).any(|held| resource_key(text(held, "/id")) == place)
    };
    match (method, path.as_slice()) {
        ("GET", ["api", "retail", "prices"]) => {
            let terms = call.parameter("$filter").unwrap_or_default().split(" and ").filter_map(|term| term.split_once(" eq ")).collect_vec();
            let is_asked = |meter: &&Value| {
                terms.iter().all(|(field, stated)| {
                    let stated = stated.trim_matches('\'').replace("''", "'");
                    match field.strip_prefix("tolower(").and_then(|field| field.strip_suffix(')')) {
                        Some(field) => text(meter, &format!("/{field}")).to_ascii_lowercase() == stated,
                        None => text(meter, &format!("/{field}")) == stated,
                    }
                })
            };
            json_reply(StatusCode::OK, &json!({ "Items": objects.values("meters").filter(is_asked).collect_vec(), "NextPageLink": null }))
        }
        ("GET", [.., "capabilities"]) => json_reply(StatusCode::OK, &json!({ "value": [objects.template("capabilities")] })),
        ("GET", [.., "all"]) => {
            let zone = place.trim_end_matches("all");
            let (shown, next) = page(call.parameter("$skipToken"), RECORD_SETS, objects.resources.iter().filter(|(held, _)| held.starts_with(zone)).map(|(_, set)| set));
            let next = next.map(|first| format!("https://management.azure.com/{address}?api-version=2018-05-01&$skipToken={first}"));
            json_reply(StatusCode::OK, &json!({ "value": shown, "nextLink": next }))
        }
        ("GET", [.., "configurations"]) => {
            let limits = json!({ "name": "max_connections", "properties": { "value": "859", "source": "system-default", "isDynamicConfig": false } });
            let version = json!({ "name": "server_version", "properties": { "value": "18.7", "source": "user-override", "isDynamicConfig": false, "isReadOnly": true } });
            json_reply(StatusCode::OK, &json!({ "value": iter::chain([&limits, &version], objects.values(&place)).collect_vec() }))
        }
        ("PUT", [.., "configurations", name]) => {
            let is_static = *name == "shared_preload_libraries";
            let parameter =
                json!({ "name": name, "properties": { "value": at(&call.body, "/properties/value"), "source": "user-override", "isDynamicConfig": !is_static, "isConfigPendingRestart": is_static } });
            objects.insert(place, parameter.clone());
            json_reply(StatusCode::OK, &parameter)
        }
        ("POST", [server @ .., "restart"]) => {
            let parameters = objects.rows(&format!("{}/configurations", resource_key(&server.join("/")))).map(|(parameter, _)| parameter.clone()).collect_vec();
            for parameter in parameters {
                objects.edit(&parameter, &json!({ "properties": { "isConfigPendingRestart": false } }));
            }
            json_reply(StatusCode::OK, &json!({}))
        }
        ("POST", [.., "providers", "Microsoft.FileShares", "locations", _, "getProvisioningRecommendation"]) => match at(&call.body, "/properties/provisionedStorageGiB").as_u64() {
            Some(size) => {
                let (iops, throughput) = ((3_000 + size).min(102_400), (100 + size.div_ceil(10)).min(10_340));
                let advised = json!({ "provisionedIOPerSec": iops, "provisionedThroughputMiBPerSec": throughput, "availableRedundancyOptions": ["Local", "Zone"] });
                json_reply(StatusCode::OK, &json!({ "properties": advised }))
            }
            None => json_reply(StatusCode::BAD_REQUEST, &json!({ "error": { "code": "InvalidRequestContent", "message": "The property 'provisionedStorageGiB' is required." } })),
        },
        ("POST", [.., "providers", _, "locations", _, action]) => objects.template(action).map_or_else(missing, |answer| json_reply(StatusCode::OK, answer)),
        ("GET", [server @ .., "instanceView"]) => match objects.resources.get(&resource_key(&server.join("/"))) {
            Some(_) => json_reply(StatusCode::OK, objects.template("instanceView").unwrap_or(&Value::Null)),
            None => missing(),
        },
        ("GET", [owner @ .., kind]) if objects.template(kind).is_some() => {
            let owner = if let [subscriptions, id, "providers", _] = owner { format!("{subscriptions}/{id}/") } else { format!("{}/", owner.join("/")) };
            let (owner, kind) = (resource_key(&owner), kind.to_ascii_lowercase());
            let listed = objects.resources.keys().filter(|held| held.starts_with(&owner) && held.split('/').nth_back(1) == Some(kind.as_str()));
            json_reply(StatusCode::OK, &json!({ "value": listed.filter_map(|held| resource(objects, held)).map(|item| merged(item, &view)).collect_vec() }))
        }
        ("GET", _) => resource(objects, &place).map_or_else(missing, |held| json_reply(StatusCode::OK, &merged(held, &view))),
        _ if !is_current(objects.resources.get(&place), call) =>
            json_reply(StatusCode::PRECONDITION_FAILED, &json!({ "error": { "code": "PreconditionFailed", "message": "The condition was not met." } })),
        ("PUT", [.., kind, name]) => {
            let number = objects.next_id().to_string();
            let etag = format!("W/\"{number}\"");
            if let Some(held) = objects.resources.get(&place) {
                let object = merged(call.body.clone(), &json!({ "id": held["id"], "name": held["name"], "type": held["type"], "etag": etag }));
                objects.insert(place, object.clone());
                return json_reply(StatusCode::OK, &object);
            }
            let identity = json!({
                "id": format!("/{address}"), "name": name, "type": format!("Microsoft.Network/{kind}"), "etag": etag,
                "properties": { "uniqueId": number, "resourceGuid": number, "vmId": number }
            });
            let object = merged(objects.instantiate(kind, &call.body), &identity);
            let object = match kind.to_ascii_lowercase().as_str() {
                "virtualmachines" => launch_machine(objects, object),
                "dnszones" => delegate_zone(objects, &place, object),
                "publicipaddresses" => {
                    let address = if text(&object, "/properties/publicIPAddressVersion") == "IPv6" { format!("2001:db8::{number}") } else { format!("203.0.113.{number}") };
                    merged(json!({ "properties": { "ipAddress": address } }), &object)
                }
                _ => object,
            };
            objects.insert(place, object.clone());
            let created = json_reply(StatusCode::CREATED, &object);
            if is_in_dns { created } else { with_operation(objects, created) }
        }
        ("POST", [.., kind, _, step @ ("start" | "powerOff" | "deallocate")]) if kind.eq_ignore_ascii_case("virtualMachines") => {
            let power = match *step {
                "start" => "running",
                "powerOff" => "stopped",
                _ => "deallocated",
            };
            objects.publish("instanceView", &json!({ "statuses": [{ "code": format!("PowerState/{power}") }] }));
            with_operation(objects, reply(StatusCode::ACCEPTED, ""))
        }
        ("PATCH", [owner @ .., "providers", "Microsoft.Resources", "tags", "default"]) => {
            let tags = json!({ "tags": at(&call.body, "/properties/tags") });
            objects.edit(&resource_key(&owner.join("/")), &tags).map_or_else(missing, |_| json_reply(StatusCode::OK, &call.body))
        }
        ("PATCH", _) => objects.edit(&place, &call.body).map_or_else(missing, |held| json_reply(StatusCode::OK, held)),
        ("DELETE", _) if objects.resources.values().any(holds) => json_reply(StatusCode::BAD_REQUEST, &json!({ "error": { "code": "InUse", "message": format!("Resource {place} is in use.") } })),
        ("DELETE", _) => match objects.remove(&place) {
            None => reply(StatusCode::NO_CONTENT, ""),
            Some(_) if is_in_dns => reply(StatusCode::OK, ""),
            Some(_) => with_operation(objects, reply(StatusCode::ACCEPTED, "")),
        },
        _ => missing(),
    }
}

fn resource_key(id: &str) -> String { id.trim_start_matches('/').to_ascii_lowercase() }

fn is_current(held: Option<&Value>, call: &Call) -> bool {
    let is_matched = |etag: &HeaderValue| held.is_none_or(|held| held["etag"].as_str() == etag.to_str().ok());
    !(held.is_some() && call.headers.contains_key(IF_NONE_MATCH)) && call.headers.get(IF_MATCH).is_none_or(is_matched)
}

fn with_operation(objects: &mut Objects, mut answer: Reply) -> Reply {
    let operation = format!("subscriptions/prod/providers/microsoft.compute/locations/westus/operations/{}", objects.next_id());
    answer.headers_mut().extend(HeaderValue::from_str(&format!("https://management.azure.com/{operation}")).map(|link| (LOCATION, link)));
    objects.insert(operation, json!({}));
    answer
}

fn resource(objects: &Objects, place: &str) -> Option<Value> {
    const REMOTE: &str = "/properties/remoteVirtualNetwork/id";
    let held = objects.resources.get(place)?;
    let list = |kind: &str| objects.rows(&format!("{place}/{kind}")).map(|(child, _)| resource(objects, child)).collect_vec();
    let users = |field: &str| {
        let pointer = format!("/properties/{field}/id");
        objects.resources.values().filter(|user| resource_key(text(user, &pointer)) == place).map(|user| json!({ "id": user["id"] })).collect_vec()
    };
    let properties = match place.split('/').nth_back(1)? {
        "virtualnetworks" => json!({ "subnets": list("subnets"), "virtualNetworkPeerings": list("virtualnetworkpeerings") }),
        "networksecuritygroups" => json!({ "subnets": users("networkSecurityGroup") }),
        "publicipaddresses" => {
            let mut configurations = objects.resources.values().flat_map(|card| array(card, "/properties/ipConfigurations"));
            let holder = configurations.find(|held| resource_key(text(held, "/properties/publicIPAddress/id")) == place);
            holder.map_or_else(|| json!({}), |held| json!({ "ipConfiguration": { "id": held["id"] } }))
        }
        "dnszones" => json!({ "numberOfRecordSets": objects.resources.keys().filter(|held| held.strip_prefix(place).is_some_and(|rest| rest.starts_with('/'))).count() }),
        "natgateways" => json!({ "subnets": users("natGateway") }),
        "routetables" => {
            let routes = array(held, "/properties/routes").iter().map(|route| {
                let id = format!("{}/routes/{}", text(held, "/id"), text(route, "/name"));
                merged(route.clone(), &json!({ "id": id, "properties": { "provisioningState": "Succeeded" } }))
            });
            json!({ "routes": routes.collect_vec(), "subnets": users("routeTable") })
        }
        "virtualnetworkpeerings" => {
            let returning = format!("{}/virtualnetworkpeerings", resource_key(text(held, REMOTE)));
            let is_connected = objects.values(&returning).any(|back| place.starts_with(&format!("{}/virtualnetworkpeerings/", resource_key(text(back, REMOTE)))));
            json!({ "peeringState": if is_connected { "Connected" } else { "Initiated" } })
        }
        _ => return Some(held.clone()),
    };
    Some(merged(held.clone(), &json!({ "properties": properties })))
}

fn delegate_zone(objects: &mut Objects, place: &str, zone: Value) -> Value {
    let servers = array(&zone, "/properties/nameServers").iter().map(|server| json!({ "nsdname": server })).collect_vec();
    for (kind, properties) in [("NS", json!({ "TTL": 172_800, "NSRecords": servers })), ("SOA", json!({ "TTL": 3_600 }))] {
        let id = format!("{}/{kind}/@", text(&zone, "/id"));
        let record = json!({ "id": id, "name": "@", "type": format!("Microsoft.Network/dnsZones/{kind}"), "etag": at(&zone, "/etag"), "properties": properties });
        objects.insert(resource_key(&format!("{place}/{kind}/@")), record);
    }
    zone
}

fn launch_machine(objects: &mut Objects, machine: Value) -> Value {
    let (id, location) = (text(&machine, "/id"), at(&machine, "/location"));
    let (group, _) = id.split_once("/Microsoft.Compute/").unwrap_or_default();
    let disk = format!("{group}/Microsoft.Compute/disks/{}", text(&machine, "/properties/storageProfile/osDisk/name"));
    objects.stock("disks", &resource_key(&disk), &json!({ "id": disk, "managedBy": id, "location": location, "properties": { "uniqueId": disk } }));
    let interfaces = array(&machine, "/properties/networkProfile/networkInterfaceConfigurations").iter().map(|wanted| {
        let interface = format!("{group}/Microsoft.Network/networkInterfaces/{}", text(wanted, "/name"));
        objects.insert(resource_key(&interface), json!({ "id": interface, "tags": wanted["tags"], "location": location, "properties": { "virtualMachine": { "id": id } } }));
        json!({ "id": interface, "properties": { "primary": true, "deleteOption": at(wanted, "/properties/deleteOption") } })
    });
    let started = json!({ "properties": { "networkProfile": { "networkInterfaces": interfaces.collect_vec() }, "storageProfile": { "osDisk": { "managedDisk": { "id": disk } } } } });
    merged(machine, &started)
}
