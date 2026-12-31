use core::iter;

use http::StatusCode;
use itertools::Itertools;
use serde_json::{Map, Value, json};

use super::{Call, Objects, array, at, json_reply, merged, page, text};
use crate::proxy::Reply;

// --- [VALUES] --------------------------------------------------------------------------

const RECORD_SETS: usize = 100;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Objects {
    pub fn publish_sku(&mut self, service: &str, region: &str, name: &str, unit: &str, tiers: &[(u32, u64)]) {
        let rates = tiers.iter().map(|(start, nanos)| {
            let price = json!({ "currencyCode": "USD", "units": (nanos / 1_000_000_000).to_string(), "nanos": nanos % 1_000_000_000 });
            json!({ "startUsageAmount": start, "unitPrice": price })
        });
        let pricing = json!([{ "pricingExpression": { "usageUnit": unit, "tieredRates": rates.collect::<Value>() } }]);
        let sku = json!({ "skuId": name, "description": name, "category": { "usageType": "OnDemand" }, "serviceRegions": [region], "pricingInfo": pricing });
        let number = self.next_id();
        self.insert(format!("v1/services/{service}/skus/{number}"), sku);
    }

    pub fn publish_quota(&mut self, project: &str, service: &str, name: &str, limits: &[(&str, &str)]) {
        let elsewhere = json!({ "dimensions": {}, "details": { "value": "1" }, "applicableLocations": [] });
        let limits = limits.iter().map(|(region, limit)| json!({ "dimensions": { "region": region }, "details": { "value": limit }, "applicableLocations": [region] }));
        let quota = json!({ "quotaId": name, "service": service, "dimensions": ["region"], "dimensionsInfos": iter::once(elsewhere).chain(limits).collect::<Value>() });
        self.insert(format!("v1/projects/{project}/locations/global/services/{service}/quotaInfos/{name}"), quota);
    }
}

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, stated) = call.route();
    let path = resolve_zones(objects, &stated);
    let path = path.iter().map(String::as_str).collect_vec();
    let place = path.join("/");
    let done = if method == "GET" { read(objects, call, &path, &place).ok_or(StatusCode::NOT_FOUND) } else { mutate(objects, call, &path, &place) };
    match done {
        Err(status) => json_reply(status, &json!({ "error": { "code": status.as_u16(), "message": format!("The resource '{place}'") } })),
        Ok(Value::Null) => {
            let name = format!("operation-{}", objects.next_id());
            let scope = path.iter().take_while(|part| objects.template(part).is_none()).join("/");
            objects.insert(format!("{scope}/operations/{name}"), json!({ "name": name, "status": "DONE" }));
            json_reply(StatusCode::OK, &json!({ "name": name, "status": "RUNNING" }))
        }
        Ok(answer) => json_reply(StatusCode::OK, &answer),
    }
}

fn resolve_zones(objects: &Objects, path: &[&str]) -> Vec<String> {
    let name = |(place, part): (usize, &&str)| {
        let zones = path.get(..place).filter(|before| before.ends_with(&["managedZones"])).map(|before| before.join("/"));
        let zone = zones.and_then(|zones| objects.values(&zones).find(|zone| zone["id"] == *part));
        zone.map_or(*part, |zone| text(zone, "/name")).to_owned()
    };
    path.iter().enumerate().map(name).collect()
}

fn read(objects: &Objects, call: &Call, path: &[&str], place: &str) -> Option<Value> {
    match path {
        ["compute", "v1", "projects", project, "aggregated", collection] => {
            let (prefix, collection) = (format!("compute/v1/projects/{project}/"), format!("/{collection}/"));
            let placed = objects.resources.keys().filter_map(|held| Some((held.strip_prefix(&prefix)?.split_once(&collection)?.0.to_owned(), resource(objects, held))));
            let scopes = placed.into_group_map().into_iter().map(|(scope, held)| (scope, json!({ (collection.trim_matches('/')): held })));
            Some(json!({ "items": scopes.collect::<Map<_, _>>() }))
        }
        ["compute", "v1", "projects", _, "regions", _, "firewallPolicies", "getEffectiveFirewalls"] => effective_firewalls(objects, call.parameter("network")?.split_once("/compute/v1/")?.1),
        ["compute", "v1", network @ .., "getEffectiveFirewalls"] => effective_firewalls(objects, &network.join("/")),
        [zone @ .., "machineTypes", _] if objects.values(&format!("{}/machineTypes", zone.join("/"))).next().is_none() => objects.template("machineTypes").cloned(),
        [.., "rrsets"] => {
            let (shown, next) = page(call.parameter("pageToken"), RECORD_SETS, objects.values(place).filter(|set| call.parameter("name").is_none_or(|name| set["name"] == name)));
            let next = next.map_or_else(|| json!({}), |first| json!({ "nextPageToken": first.to_string() }));
            Some(merged(next, &json!({ "rrsets": shown })))
        }
        [.., "managedZones"] => {
            let zones = objects.values(place).filter(|zone| call.parameter("dnsName").is_none_or(|name| zone["dnsName"] == name));
            Some(json!({ "managedZones": zones.collect_vec() }))
        }
        ["v1", "services", ..] | ["v1", "projects", _, "locations", ..] if path.len().is_multiple_of(2) => {
            let is_listed = |held: &str| {
                let parts = held.split('/').collect_vec();
                parts.len() == path.len() + 1 && iter::zip(parts, path).all(|(part, asked)| [part, "-"].contains(asked))
            };
            let listed = objects.resources.iter().filter(|(held, _)| is_listed(held)).map(|(_, object)| object);
            let (shown, next) = page(call.parameter("pageToken"), objects.page_size(5_000), listed);
            Some(json!({ (*path.last()?): shown, "nextPageToken": next.map_or_else(String::new, |next| next.to_string()) }))
        }
        ["v1", "projects", _, "locations", ..] => objects.get(place).cloned(),
        ["v1", .., "backups"] => {
            let stated = call.parameter("filter").and_then(|filter| filter.split_once([':', '='])).filter(|(field, _)| *field == "instance");
            let copies = objects.values(place).filter(|copy| stated.is_some_and(|(_, server)| copy["instance"] == server.trim_matches('"')));
            Some(json!({ "backups": copies.collect_vec() }))
        }
        [server @ .., "getLatestRecoveryTime"] => {
            let is_held = objects.resources.contains_key(&server.join("/"));
            is_held.then(|| json!({ "earliestRecoveryTime": "2026-12-20T00:00:00Z", "latestRecoveryTime": "2026-12-24T12:00:00Z" }))
        }
        [.., collection] if objects.template(collection).is_some() => Some(json!({ "items": objects.rows(place).map(|(held, _)| resource(objects, held)).collect_vec() })),
        _ => resource(objects, place),
    }
}

fn effective_firewalls(objects: &Objects, network: &str) -> Option<Value> {
    objects.resources.contains_key(&format!("compute/v1/{network}")).then_some(())?;
    let (scope, name) = network.split_once("/networks/")?;
    let firewalls = format!("compute/v1/{scope}/firewalls");
    let rules = objects.rows(&firewalls).filter_map(|(held, _)| resource(objects, held));
    let rules = rules.filter(|rule| text(rule, "/network").rsplit('/').next() == Some(name)).collect_vec();
    Some(merged(objects.template("getEffectiveFirewalls").cloned().unwrap_or_default(), &json!({ "firewalls": rules })))
}

fn mutate(objects: &mut Objects, call: &Call, path: &[&str], place: &str) -> Result<Value, StatusCode> {
    match (call.method.as_str(), path) {
        (method, ["v1", "projects", project, "locations", location, _, ..]) => {
            match method {
                "POST" => {
                    let id = ["instanceId", "snapshotId"].into_iter().find_map(|field| call.parameter(field)).ok_or(StatusCode::BAD_REQUEST)?;
                    let held = format!("{place}/{id}");
                    objects.get(&held).is_none().ok_or(StatusCode::CONFLICT)?;
                    let made = json!({ "name": held.trim_start_matches("v1/"), "state": "READY", "createTime": "2026-12-24T00:00:00.000000001Z" });
                    let mut object = merged(call.body.clone(), &made);
                    if let Some(network) = object.pointer_mut("/networks/0") {
                        *network = merged(network.take(), &json!({ "ipAddresses": ["10.0.0.2"] }));
                    }
                    objects.insert(held, object);
                }
                "PATCH" => {
                    let fields = call.parameter("updateMask").unwrap_or_default().split(',').collect_vec();
                    objects.edit(place, &fields.iter().map(|field| ((*field).to_owned(), Value::Null)).collect()).ok_or(StatusCode::NOT_FOUND)?;
                    objects.edit(place, &fields.iter().map(|field| ((*field).to_owned(), call.body[*field].clone())).collect());
                }
                _ => {
                    let has_snapshots = objects.rows(&format!("{place}/snapshots")).next().is_some();
                    (!has_snapshots || call.parameter("force") == Some("true")).ok_or(StatusCode::BAD_REQUEST)?;
                    objects.remove(place).ok_or(StatusCode::NOT_FOUND)?;
                }
            }
            let name = format!("projects/{project}/locations/{location}/operations/operation-{}", objects.next_id());
            let ended = json!({ "name": name, "done": true, "response": { "@type": "type.googleapis.com/google.protobuf.Empty" } });
            objects.insert(format!("v1/{name}"), ended);
            Ok(json!({ "name": name }))
        }
        ("POST", [zone @ .., "changes"]) => {
            let row = |set: &Value| format!("{}/rrsets/{} {}", zone.join("/"), text(set, "/name").replace('/', "%2F"), text(set, "/type"));
            let [deletions, additions] = ["/deletions", "/additions"].map(|field| array(&call.body, field));
            let is_held = |set: &Value| objects.resources.get(&row(set)).is_some_and(|held| held["ttl"] == set["ttl"] && held["rrdatas"] == set["rrdatas"]);
            deletions.iter().all(is_held).ok_or(StatusCode::PRECONDITION_FAILED)?;
            let left = deletions.iter().map(row).collect_vec();
            additions.iter().map(row).all(|set| !objects.resources.contains_key(&set) || left.contains(&set)).ok_or(StatusCode::CONFLICT)?;
            left.iter().for_each(|set| drop(objects.remove(set)));
            additions.iter().for_each(|set| objects.insert(row(set), set.clone()));
            let id = objects.next_id().to_string();
            objects.insert(format!("{place}/{id}"), json!({ "id": id, "status": "done" }));
            Ok(json!({ "id": id, "status": "pending" }))
        }
        ("POST", [owner @ .., "setLabels"]) => edited(objects, &owner.join("/"), &json!({ "labels": at(&call.body, "/labels") })),
        ("POST", [server @ .., "setDiskAutoDelete"]) => {
            let server = server.join("/");
            let mut disks = at(objects.resources.get(&server).ok_or(StatusCode::NOT_FOUND)?, "/disks").clone();
            let disk = disks.as_array_mut().into_iter().flatten().find(|disk| call.parameter("deviceName") == disk["deviceName"].as_str()).ok_or(StatusCode::BAD_REQUEST)?;
            *disk = merged(disk.take(), &json!({ "autoDelete": call.parameter("autoDelete") == Some("true") }));
            edited(objects, &server, &json!({ "disks": disks }))
        }
        ("POST", [server @ .., action @ ("resume" | "start" | "stop")]) => {
            let server = server.join("/");
            let is_suspended = objects.resources.get(&server).ok_or(StatusCode::NOT_FOUND)?["status"] == "SUSPENDED";
            (is_suspended == (*action == "resume")).ok_or(StatusCode::BAD_REQUEST)?;
            edited(objects, &server, &json!({ "status": if *action == "stop" { "TERMINATED" } else { "RUNNING" } }))
        }
        ("POST", [server @ .., "setMetadata"]) => edited(objects, &server.join("/"), &json!({ "metadata": call.body })),
        ("POST", [disk @ .., "resize"]) => edited(objects, &disk.join("/"), &json!({ "sizeGb": at(&call.body, "/sizeGb") })),
        ("POST", [owner @ .., "addPeering" | "removePeering"]) => {
            let (owner, added, name) = (owner.join("/"), at(&call.body, "/networkPeering"), at(&call.body, "/name"));
            let held = objects.resources.get(&owner).and_then(|network| network["peerings"].as_array()).cloned().unwrap_or_default();
            held.iter().all(|peering| peering["name"] != added["name"]).ok_or(StatusCode::CONFLICT)?;
            let kept = held.into_iter().filter(|peering| peering["name"] != *name).chain((!added.is_null()).then(|| added.clone()));
            edited(objects, &owner, &json!({ "peerings": kept.collect_vec() }))
        }
        ("POST", [server @ .., "restoreBackup"]) => {
            objects.insert(server.join("/"), objects.instantiate("instances", at(&call.body, "/restoreInstanceSettings")));
            Ok(Value::Null)
        }
        ("POST", [servers @ .., source, "clone"]) => {
            let (servers, name) = (servers.join("/"), text(&call.body, "/cloneContext/destinationInstanceName"));
            let (held, source) = (format!("{servers}/{name}"), objects.resources.get(&format!("{servers}/{source}")).cloned().ok_or(StatusCode::NOT_FOUND)?);
            (!objects.resources.contains_key(&held)).ok_or(StatusCode::CONFLICT)?;
            objects.insert(held, merged(source, &json!({ "name": name })));
            Ok(Value::Null)
        }
        ("POST", [.., collection]) => {
            let held = format!("{place}/{}", text(&call.body, "/name"));
            (!objects.resources.contains_key(&held)).ok_or(StatusCode::CONFLICT)?;
            let booted = if let [.., "projects", project, "zones", zone, "instances"] = path {
                json!([{ "boot": true, "autoDelete": false, "deviceName": "boot", "source": format!("projects/{project}/zones/{zone}/disks/boot") }])
            } else {
                Value::Null
            };
            let range = if text(&call.body, "/ipVersion") == "IPV6" { json!({ "address": "2600:1900:4000:7:0:1:0:0", "prefixLength": 96 }) } else { json!({}) };
            let object = merged(merged(objects.instantiate(collection, &call.body), &range), &json!({ "id": objects.next_id().to_string(), "disks": booted }));
            objects.insert(&held, object.clone());
            if *collection != "managedZones" {
                return Ok(Value::Null);
            }
            let authority = json!(["ns-cloud-a1.googledomains.com. cloud-dns-hostmaster.google.com. 1 21600 3600 259200 300"]);
            for (kind, data) in [("NS", at(&object, "/nameServers")), ("SOA", &authority)] {
                let set = json!({ "name": at(&object, "/dnsName"), "type": kind, "ttl": 21_600, "rrdatas": data });
                objects.insert(format!("{held}/rrsets/{} {kind}", text(&object, "/dnsName")), set);
            }
            Ok(object)
        }
        ("PUT", _) => {
            objects.edit(place, &json!({ "settings": null })).ok_or(StatusCode::NOT_FOUND)?;
            edited(objects, place, &call.body)
        }
        ("PATCH", [owner @ .., "updateNetworkInterface"]) => {
            let owner = owner.join("/");
            let mut interfaces = at(objects.resources.get(&owner).ok_or(StatusCode::NOT_FOUND)?, "/networkInterfaces").clone();
            let interface = interfaces.as_array_mut().into_iter().flatten().find(|held| call.parameter("networkInterface") == held["name"].as_str()).ok_or(StatusCode::NOT_FOUND)?;
            (interface["fingerprint"] == *at(&call.body, "/fingerprint")).ok_or(StatusCode::PRECONDITION_FAILED)?;
            let left = if text(&call.body, "/stackType") == "IPV4_ONLY" { json!({ "ipv6AccessConfigs": [] }) } else { json!({}) };
            let next = json!({ "fingerprint": format!("{:08}", objects.next_id()) });
            *interface = merged(merged(merged(interface.take(), &call.body), &left), &next);
            edited(objects, &owner, &json!({ "networkInterfaces": interfaces }))
        }
        ("PATCH", [.., "managedZones", _]) => {
            objects.edit(place, &call.body).ok_or(StatusCode::NOT_FOUND)?;
            let id = objects.next_id().to_string();
            objects.insert(format!("{place}/operations/{id}"), json!({ "id": id, "status": "done" }));
            Ok(json!({ "id": id, "status": "pending" }))
        }
        ("PATCH", _) => edited(objects, place, &call.body),
        ("DELETE", ["v1", "projects", project, "instances", name]) if call.parameter("enableFinalBackup") == Some("true") => {
            let removed = objects.remove(place).ok_or(StatusCode::NOT_FOUND)?;
            let copies = format!("projects/{project}/backups");
            let copy = format!("{copies}/{}", objects.values(&format!("v1/{copies}")).count() + 1);
            objects.insert(format!("v1/{copy}"), json!({ "name": copy, "instance": name, "databaseVersion": at(&removed, "/databaseVersion"), "state": "SUCCESSFUL" }));
            Ok(Value::Null)
        }
        ("DELETE", ["compute", "v1", .., "instances", _]) => {
            let removed = objects.remove(place).ok_or(StatusCode::NOT_FOUND)?;
            let deleted = array(&removed, "/disks").iter().filter(|disk| disk["autoDelete"] == true).filter_map(|disk| disk["source"].as_str());
            deleted.for_each(|source| {
                let disk = source.split_once("/compute/v1/").map_or(source, |(_, relative)| relative);
                drop(objects.remove(&format!("compute/v1/{disk}")));
            });
            Ok(Value::Null)
        }
        ("DELETE", _) => objects.remove(place).map(|_| Value::Null).ok_or(StatusCode::NOT_FOUND),
        _ => Err(StatusCode::NOT_FOUND),
    }
}

fn edited(objects: &mut Objects, place: &str, stated: &Value) -> Result<Value, StatusCode> { objects.edit(place, stated).map(|_| Value::Null).ok_or(StatusCode::NOT_FOUND) }

fn resource(objects: &Objects, place: &str) -> Option<Value> {
    let held = objects.resources.get(place)?;
    let scope = match place.split('/').collect_vec()[..] {
        [.., "zones", zone, _, _] => json!({ "zone": format!("zones/{zone}") }),
        [.., "regions", region, _, _] => json!({ "region": format!("regions/{region}") }),
        _ => json!({}),
    };
    let peerings = held["peerings"].as_array().into_iter().flatten().map(|peering| {
        let remote = objects.resources.get(&format!("compute/v1/{}", text(peering, "/network"))).and_then(|remote| remote["peerings"].as_array());
        let is_returned = remote.into_iter().flatten().any(|back| place.ends_with(text(back, "/network")));
        merged(peering.clone(), &json!({ "state": if is_returned { "ACTIVE" } else { "INACTIVE" } }))
    });
    let holds = |instance: &Value| array(instance, "/networkInterfaces").iter().any(|interface| at(interface, "/ipv6AccessConfigs/0/externalIpv6") == at(held, "/address"));
    let users = objects.resources.iter().filter(|(path, instance)| text(held, "/ipVersion") == "IPV6" && path.contains("/instances/") && holds(instance));
    let links = json!({
        "selfLink": format!("https://www.googleapis.com/{place}"),
        "users": held.get("users").cloned().unwrap_or_else(|| json!(users.map(|(path, _)| format!("https://www.googleapis.com/{path}")).collect_vec())),
        "peerings": peerings.collect_vec()
    });
    Some(merged(merged(held.clone(), &scope), &links))
}
