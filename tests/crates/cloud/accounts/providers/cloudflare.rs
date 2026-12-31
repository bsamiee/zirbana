use base64::{Engine, prelude::BASE64_STANDARD};
use http::StatusCode;
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Call, Objects, array, at, json_reply, merged};
use crate::proxy::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let path = path.get(2..).unwrap_or_default();
    let place = path.join("/");
    let configuration = || objects.resources.get(&place).or_else(|| objects.template("configurations")).unwrap_or(&Value::Null);
    let missing = || failed(StatusCode::NOT_FOUND, 1_003, "not found");
    match (method, path) {
        ("GET", [.., "configurations"]) => done(configuration()),
        ("PUT", [.., "configurations"]) => {
            let (config, current) = (at(&call.body, "/config"), configuration());
            let version = at(current, "/version").as_u64().map(|version| version + u64::from(at(current, "/config") != config));
            let written = json!({ "config": config, "source": "cloudflare", "version": version });
            objects.insert(place, written.clone());
            done(&written)
        }
        ("GET", ["accounts", account, "cfd_tunnel", tunnel, "token"]) => {
            let secret = objects.resources.get(&format!("accounts/{account}/cfd_tunnel/{tunnel}")).map(|held| &held["tunnel_secret"]);
            done(&json!(BASE64_STANDARD.encode(json!({ "a": account, "t": tunnel, "s": secret }).to_string())))
        }
        ("PATCH", [.., "cfd_tunnel", _]) => {
            let secret = at(&call.body, "/tunnel_secret");
            let is_long_enough = secret.as_str().and_then(|secret| BASE64_STANDARD.decode(secret).ok()).is_some_and(|secret| secret.len() >= 32);
            let is_usable = secret.is_null() || is_long_enough;
            if is_usable { objects.edit(&place, &call.body).map_or_else(missing, done) } else { failed(StatusCode::BAD_REQUEST, 1_003, "the secret needs at least 32 bytes") }
        }
        ("GET", [tunnel @ .., "connectors", connector]) => objects.resources.get(&format!("{}/connections/{connector}", tunnel.join("/"))).map_or_else(missing, done),
        ("GET", [.., "connections"]) => done(&json!(objects.values(&place).filter(|connector| !array(connector, "/conns").is_empty()).collect_vec())),
        ("DELETE", [.., "connections"]) => {
            let is_asked = |connector: &str| call.parameter("client_id").is_none_or(|client| connector.ends_with(client));
            let ended = objects.rows(&place).map(|(connector, _)| connector.clone()).filter(|connector| is_asked(connector)).collect_vec();
            for connector in ended {
                objects.edit(&connector, &json!({ "conns": [] }));
            }
            done(&Value::Null)
        }
        ("GET", [zone @ .., "phases", _, "entrypoint"]) => objects.values(&zone.join("/")).next().map_or_else(|| failed(StatusCode::NOT_FOUND, 10_003, "could not find entrypoint ruleset"), done),
        ("POST" | "PATCH" | "DELETE", [zone @ .., ruleset, "rules"] | [zone @ .., ruleset, "rules", _]) => {
            let named = path.last().filter(|part| **part != "rules");
            let owner = zone.iter().chain([ruleset]).join("/");
            let rules = objects.resources.get(&owner).and_then(|held| held["rules"].as_array()).cloned().unwrap_or_default();
            let id = named.map_or_else(|| objects.next_id().to_string(), |id| (*id).to_owned());
            let kept = rules.into_iter().filter(|rule| rule["id"] != id.as_str());
            let written = (method != "DELETE").then(|| merged(call.body.clone(), &json!({ "id": id })));
            objects.edit(&owner, &json!({ "rules": kept.chain(written).collect_vec() })).map_or_else(|| failed(StatusCode::NOT_FOUND, 10_003, "could not find ruleset"), done)
        }
        ("GET", ["zones", zone, "dns_records", "usage"]) => {
            let used = objects.values(&format!("zones/{zone}/dns_records")).count();
            done(&merged(objects.template("usage").cloned().unwrap_or_default(), &json!({ "record_usage": used })))
        }
        ("GET", ["zones", _, setting @ ("dns_settings" | "dnssec")]) => done(objects.resources.get(&place).or_else(|| objects.template(setting)).unwrap_or(&Value::Null)),
        ("PATCH", ["zones", _, "dns_settings"]) => {
            let held = objects.resources.get(&place).or_else(|| objects.template("dns_settings")).cloned().unwrap_or_default();
            let settings = merged(held, &call.body);
            objects.insert(place, settings.clone());
            done(&settings)
        }
        ("POST", ["zones", zone, "dns_records", "batch"]) => {
            let records = format!("zones/{zone}/dns_records");
            let rows = |field: &str| array(&call.body, field).iter();
            let is_enterprise = objects.resources.get(&format!("zones/{zone}")).is_some_and(|zone| *at(zone, "/plan/legacy_id") == "enterprise");
            let shortest = if is_enterprise { 30 } else { 60 };
            if rows("/patches").chain(rows("/posts")).filter_map(|row| row["ttl"].as_u64()).any(|ttl| ttl != 1 && !(shortest..=86_400).contains(&ttl)) {
                let cause = json!({ "code": 9_021, "message": format!("Invalid TTL. Must be between {shortest} and 86400 seconds, or 1 for automatic") });
                let refusal = json!({ "code": 1_004, "message": "DNS Validation Error", "error_chain": [cause] });
                return json_reply(StatusCode::BAD_REQUEST, &json!({ "success": false, "errors": [refusal], "messages": [], "result": null }));
            }
            let record_path = |row: &Value| format!("{records}/{}", row["id"].as_str().unwrap_or_default());
            let deleted = rows("/deletes").map(record_path).collect_vec();
            let patched = rows("/patches").map(|row| (record_path(row), row)).collect_vec();
            if !deleted.iter().chain(patched.iter().map(|(row, _)| row)).all(|row| objects.resources.contains_key(row)) {
                return failed(StatusCode::NOT_FOUND, 81_044, "Record does not exist.");
            }
            deleted.iter().for_each(|row| drop(objects.remove(row)));
            for (row, stated) in patched {
                objects.edit(&row, stated);
            }
            for row in rows("/posts") {
                let id = objects.next_id().to_string();
                objects.stock("dns_records", &format!("{records}/{id}"), &merged(row.clone(), &json!({ "id": id })));
            }
            done(&json!({}))
        }
        ("POST", [.., collection]) => {
            let is_taken = *collection != "rulesets" && objects.values(&place).any(|held| held["name"] == *at(&call.body, "/name") && held["deleted_at"].is_null());
            if is_taken {
                return failed(StatusCode::CONFLICT, 1_013, "You already have one with this name");
            }
            let id = objects.next_id().to_string();
            let mut object = merged(objects.instantiate(collection, &call.body), &json!({ "id": id }));
            for rule in object.get_mut("rules").and_then(Value::as_array_mut).into_iter().flatten() {
                rule["id"] = json!(objects.next_id().to_string());
            }
            objects.insert(format!("{place}/{id}"), object.clone());
            done(&object)
        }
        ("GET", [.., collection @ ("zones" | "cfd_tunnel" | "dns_records" | "accounts" | "certificate_packs" | "custom_certificates")]) => {
            let names = call.parameters("name").collect_vec();
            let is_asked = |held: &&Value| held["deleted_at"].is_null() && (names.is_empty() || held["name"].as_str().is_some_and(|name| names.contains(&name)));
            let listed =
                if *collection == "accounts" { vec![json!({ "id": "023e105f4ecef8ad9ca31a8372d0c353", "name": "Example" })] } else { objects.values(&place).filter(is_asked).cloned().collect() };
            let [page, size] = call.pagination(if *collection == "dns_records" { 100 } else { 20 });
            let shown = listed.iter().skip((page - 1) * size).take(size).collect_vec();
            let info = json!({ "page": page, "per_page": size, "count": shown.len(), "total_count": listed.len(), "total_pages": listed.len().div_ceil(size) });
            json_reply(StatusCode::OK, &json!({ "success": true, "errors": [], "messages": [], "result": shown, "result_info": info }))
        }
        ("GET", _) => objects.resources.get(&place).map_or_else(missing, done),
        ("DELETE", [.., "cfd_tunnel", _]) => objects.edit(&place, &json!({ "deleted_at": "2026-12-24T00:00:00Z" })).map_or_else(missing, done),
        ("DELETE", _) => objects.remove(&place).as_ref().map_or_else(missing, done),
        _ => failed(StatusCode::NOT_FOUND, 7_003, "No route for that URI"),
    }
}

fn done(result: &Value) -> Reply { json_reply(StatusCode::OK, &json!({ "success": true, "errors": [], "messages": [], "result": result })) }

fn failed(status: StatusCode, code: u32, message: &str) -> Reply { json_reply(status, &json!({ "success": false, "errors": [{ "code": code, "message": message }], "messages": [], "result": null })) }
