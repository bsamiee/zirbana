use base64::{Engine, prelude::BASE64_STANDARD};
use http::StatusCode;
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Answered, Call, Objects, array, at, found, json_reply, merged};
use crate::proxy::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Answered {
    let (method, path) = call.route();
    let path = path.get(2..).unwrap_or_default();
    let place = path.join("/");
    let configuration = || objects.get(&place).or_else(|| objects.template("configurations")).unwrap_or(&Value::Null);
    match (method, path) {
        ("GET", [.., "configurations"]) => Ok(done(configuration())),
        ("PUT", [tunnel @ .., "configurations"]) => {
            objects.get(&tunnel.join("/")).ok_or(StatusCode::NOT_FOUND)?;
            let (config, current) = (at(&call.body, "/config"), configuration());
            let version = at(current, "/version").as_u64().map(|version| version + u64::from(at(current, "/config") != config));
            let written = json!({ "config": config, "source": "cloudflare", "version": version });
            objects.insert(&place, written.clone());
            Ok(done(&written))
        }
        ("GET", ["accounts", account, "cfd_tunnel", tunnel, "token"]) => {
            let secret = &objects.get(&format!("accounts/{account}/cfd_tunnel/{tunnel}")).ok_or(StatusCode::NOT_FOUND)?["tunnel_secret"];
            Ok(done(&json!(BASE64_STANDARD.encode(json!({ "a": account, "t": tunnel, "s": secret }).to_string()))))
        }
        ("PATCH", [.., "cfd_tunnel", _]) => {
            let secret = at(&call.body, "/tunnel_secret");
            let is_long_enough = secret.as_str().and_then(|secret| BASE64_STANDARD.decode(secret).ok()).is_some_and(|secret| secret.len() >= 32);
            (secret.is_null() || is_long_enough).ok_or(StatusCode::BAD_REQUEST)?;
            objects.edit(&place, &call.body).map(done).ok_or(StatusCode::NOT_FOUND)
        }
        ("GET", [tunnel @ .., "connectors", connector]) => objects.get(&format!("{}/connections/{connector}", tunnel.join("/"))).map(done).ok_or(StatusCode::NOT_FOUND),
        ("GET", [.., "connections"]) => Ok(done(&json!(objects.values(&place).filter(|connector| !array(connector, "/conns").is_empty()).collect_vec()))),
        ("DELETE", [.., "connections"]) => {
            let is_asked = |connector: &str| call.parameter("client_id").is_none_or(|client| connector.ends_with(client));
            let ended = objects.rows(&place).map(|(connector, _)| connector.clone()).filter(|connector| is_asked(connector)).collect_vec();
            for connector in ended {
                objects.edit(&connector, &json!({ "conns": [] }));
            }
            Ok(done(&Value::Null))
        }
        ("GET", [zone @ .., "phases", _, "entrypoint"]) => objects.values(&zone.join("/")).next().map(done).ok_or(StatusCode::NOT_FOUND),
        ("POST" | "PATCH" | "DELETE", [zone @ .., ruleset, "rules"] | [zone @ .., ruleset, "rules", _]) => {
            let named = path.last().filter(|part| **part != "rules");
            let owner = zone.iter().chain([ruleset]).join("/");
            let rules = objects.get(&owner).and_then(|held| held["rules"].as_array()).cloned().unwrap_or_default();
            let id = named.map_or_else(|| objects.next_id().to_string(), |id| (*id).to_owned());
            let kept = rules.into_iter().filter(|rule| rule["id"] != id.as_str());
            let written = (method != "DELETE").then(|| merged(call.body.clone(), &json!({ "id": id })));
            objects.edit(&owner, &json!({ "rules": kept.chain(written).collect_vec() })).map(done).ok_or(StatusCode::NOT_FOUND)
        }
        ("GET", ["zones", zone, "dns_records", "usage"]) => {
            let used = objects.values(&format!("zones/{zone}/dns_records")).count();
            Ok(done(&merged(objects.template("usage").cloned().unwrap_or_default(), &json!({ "record_usage": used }))))
        }
        ("GET" | "PUT", ["accounts", account, "r2", "buckets", bucket, setting @ ..]) if !setting.is_empty() => {
            objects.get(&format!("accounts/{account}/r2/buckets/{bucket}")).ok_or(StatusCode::NOT_FOUND)?;
            let held = objects.get(&place).or_else(|| objects.template(&setting.join("/"))).cloned().unwrap_or_default();
            let settings = if method == "PUT" { merged(held, &call.body) } else { held };
            objects.insert(&place, settings.clone());
            Ok(done(&settings))
        }
        ("GET", ["zones", _, setting @ ("dns_settings" | "dnssec")]) => Ok(done(objects.get(&place).or_else(|| objects.template(setting)).unwrap_or(&Value::Null))),
        ("PATCH", ["zones", _, "dns_settings"]) => {
            let held = objects.get(&place).or_else(|| objects.template("dns_settings")).cloned().unwrap_or_default();
            let settings = merged(held, &call.body);
            objects.insert(&place, settings.clone());
            Ok(done(&settings))
        }
        ("POST", ["zones", zone, "dns_records", "batch"]) => {
            let records = format!("zones/{zone}/dns_records");
            let rows = |field: &str| array(&call.body, field).iter();
            let is_enterprise = objects.get(&format!("zones/{zone}")).is_some_and(|zone| *at(zone, "/plan/legacy_id") == "enterprise");
            let shortest = if is_enterprise { 30 } else { 60 };
            if rows("/patches").chain(rows("/posts")).filter_map(|row| row["ttl"].as_u64()).any(|ttl| ttl != 1 && !(shortest..=86_400).contains(&ttl)) {
                let cause = json!({ "code": 9_021, "message": format!("Invalid TTL. Must be between {shortest} and 86400 seconds, or 1 for automatic") });
                let refusal = json!({ "code": 1_004, "message": "DNS Validation Error", "error_chain": [cause] });
                return Ok(json_reply(StatusCode::BAD_REQUEST, &json!({ "success": false, "errors": [refusal] })));
            }
            let record_path = |row: &Value| format!("{records}/{}", row["id"].as_str().unwrap_or_default());
            let deleted = rows("/deletes").map(record_path).collect_vec();
            let patched = rows("/patches").map(|row| (record_path(row), row)).collect_vec();
            deleted.iter().chain(patched.iter().map(|(row, _)| row)).all(|row| objects.get(row).is_some()).ok_or(StatusCode::NOT_FOUND)?;
            deleted.iter().for_each(|row| drop(objects.remove(row)));
            for (row, stated) in patched {
                objects.edit(&row, stated);
            }
            for row in rows("/posts") {
                let id = objects.next_id();
                objects.stock(&format!("{records}/{id}"), row);
            }
            Ok(done(&json!({})))
        }
        ("POST", [.., collection]) => {
            let is_taken = *collection != "rulesets" && objects.values(&place).any(|held| held["name"] == *at(&call.body, "/name") && held["deleted_at"].is_null());
            (!is_taken).ok_or(StatusCode::CONFLICT)?;
            let rules = array(&call.body, "/rules").iter().map(|rule| merged(rule.clone(), &json!({ "id": objects.next_id().to_string() }))).collect_vec();
            let stated = if rules.is_empty() { call.body.clone() } else { merged(call.body.clone(), &json!({ "rules": rules })) };
            let id = objects.next_id();
            Ok(done(&objects.create(&format!("{place}/{id}"), &stated)))
        }
        ("GET", [.., collection @ ("zones" | "cfd_tunnel" | "dns_records" | "accounts" | "certificate_packs" | "custom_certificates")]) => {
            let names = call.parameters("name").collect_vec();
            let is_asked = |held: &&Value| held["deleted_at"].is_null() && (names.is_empty() || held["name"].as_str().is_some_and(|name| names.contains(&name)));
            let listed =
                if *collection == "accounts" { vec![json!({ "id": "023e105f4ecef8ad9ca31a8372d0c353", "name": "Example" })] } else { objects.values(&place).filter(is_asked).cloned().collect() };
            let [page, size] = call.pagination(if *collection == "dns_records" { 100 } else { 20 });
            let shown = listed.iter().skip((page - 1) * size).take(size).collect_vec();
            let info = json!({ "page": page, "per_page": size, "count": shown.len(), "total_count": listed.len(), "total_pages": listed.len().div_ceil(size) });
            Ok(found(&json!({ "success": true, "result": shown, "result_info": info })))
        }
        ("GET", _) => objects.get(&place).map(done).ok_or(StatusCode::NOT_FOUND),
        ("DELETE", [.., "cfd_tunnel", _]) => objects.edit(&place, &json!({ "deleted_at": "2026-12-24T00:00:00Z" })).map(done).ok_or(StatusCode::NOT_FOUND),
        ("DELETE", _) => objects.remove(&place).as_ref().map(done).ok_or(StatusCode::NOT_FOUND),
        _ => Err(StatusCode::NOT_FOUND),
    }
}

fn done(result: &Value) -> Reply { found(&json!({ "success": true, "result": result })) }
