use core::iter;

use http::header::{IF_MATCH, IF_NONE_MATCH, LOCATION};
use http::{HeaderValue, Method, StatusCode};
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Answered, Call, Objects, array, at, found, json_reply, merged, page, text};
use crate::proxy::{Reply, reply};

// --- [VALUES] --------------------------------------------------------------------------

const RECORD_SETS: usize = 100;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Objects {
    pub fn publish_meter(&mut self, stated: &Value, unit: &str, tiers: &[(f64, f64)]) {
        let named = merged(json!({ "skuName": stated["meterName"], "skuId": stated["productName"], "meterId": stated["meterName"] }), stated);
        for (start, price) in tiers {
            let number = self.next_id();
            self.stock(&format!("meters/{number:08}"), &merged(named.clone(), &json!({ "unitOfMeasure": unit, "tierMinimumUnits": start, "retailPrice": price })));
        }
    }
}

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Answered {
    let answered = respond(objects, call)?;
    let is_database = resource_key(&call.path.join("/")).rsplit_once("providers/").is_some_and(|(_, resource)| resource.starts_with("microsoft.dbforpostgresql/flexibleservers/"));
    let is_change = matches!(call.method, Method::PUT | Method::PATCH | Method::POST);
    Ok(if is_database && is_change { with_operation(objects, reply(StatusCode::ACCEPTED, "")) } else { answered })
}

fn respond(objects: &mut Objects, call: &Call) -> Answered {
    let (method, path) = call.route();
    let address = path.join("/");
    let place = resource_key(&address);
    let is_in_dns = place.contains("/dnszones/");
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
            Ok(found(&json!({ "Items": objects.values("meters").filter(is_asked).collect_vec(), "NextPageLink": null })))
        }
        ("GET", [.., "capabilities"]) => Ok(found(&json!({ "value": [objects.template("capabilities")] }))),
        ("GET", [.., "all"]) => {
            let zone = place.trim_end_matches("all");
            let (shown, next) = page(call.parameter("$skipToken"), RECORD_SETS, objects.resources.iter().filter(|(held, _)| held.starts_with(zone)).map(|(_, set)| set));
            let next = next.map(|first| format!("https://management.azure.com/{address}?api-version=2018-05-01&$skipToken={first}"));
            Ok(found(&json!({ "value": shown, "nextLink": next })))
        }
        ("GET", [.., "configurations"]) => {
            let limits = json!({ "name": "max_connections", "properties": { "value": "859", "source": "system-default", "isDynamicConfig": false } });
            let version = json!({ "name": "server_version", "properties": { "value": "18.7", "source": "user-override", "isDynamicConfig": false, "isReadOnly": true } });
            Ok(found(&json!({ "value": iter::chain([&limits, &version], objects.values(&place)).collect_vec() })))
        }
        ("PUT", [server @ .., "configurations", name]) => {
            objects.get(&server.join("/")).ok_or(StatusCode::NOT_FOUND)?;
            let is_static = *name == "shared_preload_libraries";
            let parameter =
                json!({ "name": name, "properties": { "value": at(&call.body, "/properties/value"), "source": "user-override", "isDynamicConfig": !is_static, "isConfigPendingRestart": is_static } });
            objects.insert(&place, parameter.clone());
            Ok(found(&parameter))
        }
        ("POST", [server @ .., "restart"]) => {
            let server = server.join("/");
            objects.get(&server).ok_or(StatusCode::NOT_FOUND)?;
            let parameters = objects.rows(&format!("{server}/configurations")).map(|(parameter, _)| parameter.clone()).collect_vec();
            for parameter in parameters {
                objects.edit(&parameter, &json!({ "properties": { "isConfigPendingRestart": false } }));
            }
            Ok(found(&json!({})))
        }
        ("POST", [.., "providers", "Microsoft.FileShares", "locations", _, "getProvisioningRecommendation"]) => {
            let size = at(&call.body, "/properties/provisionedStorageGiB").as_u64().ok_or(StatusCode::BAD_REQUEST)?;
            let (iops, throughput) = ((3_000 + size).min(102_400), (100 + size.div_ceil(10)).min(10_340));
            let advised = json!({ "provisionedIOPerSec": iops, "provisionedThroughputMiBPerSec": throughput, "availableRedundancyOptions": ["Local", "Zone"] });
            Ok(found(&json!({ "properties": advised })))
        }
        ("POST", [.., "providers", _, "locations", _, action]) => objects.template(action).map(found).ok_or(StatusCode::NOT_FOUND),
        ("GET", [server @ .., "instanceView"]) => {
            objects.get(&server.join("/")).ok_or(StatusCode::NOT_FOUND)?;
            Ok(found(objects.template("instanceView").unwrap_or(&Value::Null)))
        }
        ("GET", [owner @ .., kind]) if objects.template(kind).is_some() => {
            let owner = if let [subscriptions, id, "providers", _] = owner { format!("{subscriptions}/{id}/") } else { format!("{}/", owner.join("/")) };
            let (owner, kind) = (resource_key(&owner), kind.to_ascii_lowercase());
            let listed = objects.resources.keys().filter(|held| held.starts_with(&owner) && held.split('/').nth_back(1) == Some(kind.as_str()));
            Ok(found(&json!({ "value": listed.filter_map(|held| resource(objects, held)).map(|item| merged(item, &view)).collect_vec() })))
        }
        ("GET", _) => resource(objects, &place).map(|held| found(&merged(held, &view))).ok_or(StatusCode::NOT_FOUND),
        _ if !is_current(objects.get(&place), call) => Err(StatusCode::PRECONDITION_FAILED),
        ("PUT", [.., kind, _]) => {
            let number = objects.next_id().to_string();
            let etag = format!("W/\"{number}\"");
            if let Some(held) = objects.get(&place) {
                let object = merged(call.body.clone(), &json!({ "id": held["id"], "name": held["name"], "type": held["type"], "etag": etag }));
                objects.insert(&place, object.clone());
                return Ok(found(&object));
            }
            let own = json!({ "type": format!("Microsoft.Network/{kind}"), "etag": etag, "properties": { "uniqueId": number, "resourceGuid": number, "vmId": number } });
            let object = objects.create(&address, &merged(call.body.clone(), &own));
            let object = match kind.to_ascii_lowercase().as_str() {
                "virtualmachines" => launch_machine(objects, object),
                "dnszones" => delegate_zone(objects, &place, object),
                "publicipaddresses" => {
                    let address = if text(&object, "/properties/publicIPAddressVersion") == "IPv6" { format!("2001:db8::{number}") } else { format!("203.0.113.{number}") };
                    merged(json!({ "properties": { "ipAddress": address } }), &object)
                }
                _ => object,
            };
            objects.insert(&place, object.clone());
            let created = json_reply(StatusCode::CREATED, &object);
            Ok(if is_in_dns { created } else { with_operation(objects, created) })
        }
        ("POST", [machine @ .., "attachDetachDataDisks"]) => {
            move_disks(objects, &machine.join("/"), &call.body)?;
            Ok(with_operation(objects, reply(StatusCode::ACCEPTED, "")))
        }
        ("POST", [machine @ .., step @ ("start" | "powerOff" | "deallocate")]) => {
            objects.get(&machine.join("/")).ok_or(StatusCode::NOT_FOUND)?;
            let power = match *step {
                "start" => "running",
                "powerOff" => "stopped",
                _ => "deallocated",
            };
            objects.publish("instanceView", &json!({ "statuses": [{ "code": format!("PowerState/{power}") }] }));
            Ok(with_operation(objects, reply(StatusCode::ACCEPTED, "")))
        }
        ("PATCH", [owner @ .., "providers", "Microsoft.Resources", "tags", "default"]) => {
            let tags = json!({ "tags": at(&call.body, "/properties/tags") });
            objects.edit(&owner.join("/"), &tags).map(|_| found(&call.body)).ok_or(StatusCode::NOT_FOUND)
        }
        ("PATCH", _) => objects.edit(&place, &call.body).map(found).ok_or(StatusCode::NOT_FOUND),
        ("DELETE", _) if objects.resources.values().any(holds) => Err(StatusCode::BAD_REQUEST),
        ("DELETE", _) => Ok(match objects.remove(&place) {
            None => reply(StatusCode::NO_CONTENT, ""),
            Some(_) if is_in_dns => reply(StatusCode::OK, ""),
            Some(_) => with_operation(objects, reply(StatusCode::ACCEPTED, "")),
        }),
        _ => Err(StatusCode::NOT_FOUND),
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
    objects.insert(&operation, json!({}));
    answer
}

fn resource(objects: &Objects, place: &str) -> Option<Value> {
    const REMOTE: &str = "/properties/remoteVirtualNetwork/id";
    let held = objects.get(place)?;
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
        objects.insert(&format!("{place}/{kind}/@"), record);
    }
    zone
}

fn move_disks(objects: &mut Objects, machine: &str, stated: &Value) -> Answered<()> {
    let held = objects.get(machine).ok_or(StatusCode::NOT_FOUND)?;
    let (owner, leaving) = (held["id"].clone(), array(stated, "/dataDisksToDetach").iter().map(|disk| resource_key(text(disk, "/diskId"))).collect_vec());
    let left = array(held, "/properties/storageProfile/dataDisks").iter().filter(|slot| !leaving.contains(&resource_key(text(slot, "/managedDisk/id")))).cloned().collect_vec();
    let arriving = array(stated, "/dataDisksToAttach").iter().zip(left.len()..);
    let added = arriving.map(|(disk, free)| merged(json!({ "lun": free, "managedDisk": { "id": disk["diskId"] } }), disk)).collect_vec();
    for slot in &added {
        let disk = resource_key(text(slot, "/managedDisk/id"));
        objects.get(&disk).ok_or(StatusCode::NOT_FOUND)?["managedBy"].is_null().ok_or(StatusCode::CONFLICT)?;
        objects.edit(&disk, &json!({ "managedBy": owner }));
    }
    for disk in leaving {
        objects.edit(&disk, &json!({ "managedBy": null })).ok_or(StatusCode::NOT_FOUND)?;
    }
    objects.edit(machine, &json!({ "properties": { "storageProfile": { "dataDisks": left.iter().chain(&added).collect_vec() } } }));
    Ok(())
}

fn launch_machine(objects: &mut Objects, machine: Value) -> Value {
    let (id, location) = (text(&machine, "/id"), at(&machine, "/location"));
    let (group, _) = id.split_once("/Microsoft.Compute/").unwrap_or_default();
    let disk = format!("{group}/Microsoft.Compute/disks/{}", text(&machine, "/properties/storageProfile/osDisk/name"));
    objects.stock(&disk, &json!({ "managedBy": id, "location": location, "properties": { "uniqueId": disk } }));
    let interfaces = array(&machine, "/properties/networkProfile/networkInterfaceConfigurations").iter().map(|wanted| {
        let interface = format!("{group}/Microsoft.Network/networkInterfaces/{}", text(wanted, "/name"));
        let configured = array(wanted, "/properties/ipConfigurations").iter().map(|stated| {
            let public = at(stated, "/properties/publicIPAddressConfiguration");
            let address = public["name"].as_str().map(|name| format!("{group}/Microsoft.Network/publicIPAddresses/{name}"));
            if let Some(address) = &address {
                objects.stock(address, &merged(json!({ "location": location, "properties": { "resourceGuid": address, "ipAddress": "198.51.100.7" } }), public));
            }
            let own = json!({ "privateIPAddress": "10.0.0.4", "privateIPAddressVersion": "IPv4", "publicIPAddress": address.map(|address| json!({ "id": address })) });
            merged(stated.clone(), &json!({ "id": format!("{interface}/ipConfigurations/{}", text(stated, "/name")), "properties": own }))
        });
        let card = json!({ "virtualMachine": { "id": id }, "ipConfigurations": configured.collect_vec() });
        objects.stock(&interface, &json!({ "tags": wanted["tags"], "location": location, "properties": card }));
        json!({ "id": interface, "properties": { "primary": true, "deleteOption": at(wanted, "/properties/deleteOption") } })
    });
    let started = json!({ "properties": { "networkProfile": { "networkInterfaces": interfaces.collect_vec() }, "storageProfile": { "osDisk": { "managedDisk": { "id": disk } } } } });
    merged(machine, &started)
}
