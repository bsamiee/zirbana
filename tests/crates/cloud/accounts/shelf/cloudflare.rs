use http::StatusCode;
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Call, Objects, at, json as answered, merged};
use crate::internet::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let path = path.get(2..).unwrap_or_default();
    let place = path.iter().join("/");
    match (method, path) {
        ("GET", [.., "configurations"]) => objects.held.get(&place).map_or_else(|| done(&objects.published("configurations")), done),
        ("PUT", [.., "configurations"]) => {
            let held = objects.held.get(&place).cloned().unwrap_or_else(|| objects.published("configurations"));
            let written = json!({ "config": at(&call.body, "/config"), "source": "cloudflare", "version": at(&held, "/version").as_u64().map(|version| version + 1) });
            objects.hold(place, written.clone());
            done(&written)
        }
        ("GET", [.., "token"]) => done(&json!("eyJhIjoiNWFiNGU5Z")),
        ("DELETE", [.., "connections"]) => done(&Value::Null),
        ("GET", [zone @ .., "phases", _, "entrypoint"]) =>
            objects.within(&zone.iter().join("/")).next().map_or_else(|| failed(StatusCode::NOT_FOUND, 10_003, "could not find entrypoint ruleset"), done),
        ("POST" | "PATCH" | "DELETE", [zone @ .., ruleset, "rules"] | [zone @ .., ruleset, "rules", _]) => {
            let named = path.last().filter(|part| **part != "rules");
            let owner = zone.iter().chain([ruleset]).join("/");
            let rules = objects.held.get(&owner).and_then(|held| held["rules"].as_array()).cloned().unwrap_or_default();
            let id = named.map_or_else(|| objects.number().to_string(), |id| (*id).to_owned());
            let kept = rules.into_iter().filter(|rule| rule["id"] != id.as_str());
            let written = (method != "DELETE").then(|| merged(call.body.clone(), &json!({ "id": id })));
            objects.edit(&owner, &json!({ "rules": kept.chain(written).collect_vec() })).as_ref().map_or_else(|| failed(StatusCode::NOT_FOUND, 10_003, "could not find ruleset"), done)
        }
        ("POST", ["zones", zone, "dns_records", "batch"]) => {
            let records = format!("zones/{zone}/dns_records");
            let named = |rows: &Value| rows.as_array().cloned().unwrap_or_default();
            let deleted = named(at(&call.body, "/deletes")).iter().map(|row| format!("{records}/{}", row["id"].as_str().unwrap_or_default())).collect_vec();
            let patched = named(at(&call.body, "/patches")).into_iter().map(|row| (format!("{records}/{}", at(&row, "/id").as_str().unwrap_or_default()), row)).collect_vec();
            if !deleted.iter().chain(patched.iter().map(|(row, _)| row)).all(|row| objects.held.contains_key(row)) {
                return failed(StatusCode::NOT_FOUND, 81_044, "Record does not exist.");
            }
            deleted.iter().for_each(|row| drop(objects.remove(row)));
            patched.iter().for_each(|(row, stated)| drop(objects.edit(row, stated)));
            for row in named(at(&call.body, "/posts")) {
                let id = objects.number().to_string();
                objects.stock("dns_records", &format!("{records}/{id}"), &merged(row, &json!({ "id": id })));
            }
            done(&json!({}))
        }
        ("POST", [.., collection]) => {
            let is_taken = *collection != "rulesets" && objects.within(&place).any(|held| held["name"] == *at(&call.body, "/name") && held["deleted_at"].is_null());
            if is_taken {
                return failed(StatusCode::CONFLICT, 1_013, "You already have one with this name");
            }
            let object = merged(objects.like(collection, &call.body), &json!({ "id": objects.number().to_string() }));
            objects.hold(format!("{place}/{}", at(&object, "/id").as_str().unwrap_or_default()), object.clone());
            done(&object)
        }
        ("GET", [.., collection @ ("zones" | "cfd_tunnel" | "dns_records" | "accounts")]) => {
            let names = call.every("name").collect_vec();
            let is_asked = |held: &&Value| held["deleted_at"].is_null() && (names.is_empty() || held["name"].as_str().is_some_and(|name| names.contains(&name)));
            let listed =
                if *collection == "accounts" { vec![json!({ "id": "023e105f4ecef8ad9ca31a8372d0c353", "name": "Example" })] } else { objects.within(&place).filter(is_asked).cloned().collect() };
            let default = if *collection == "dns_records" { 100 } else { 20 };
            let [page, size] = [("page", 1), ("per_page", default)].map(|(field, stated)| call.asks(field).and_then(|count| count.parse().ok()).unwrap_or(stated));
            let shown = listed.iter().skip((page - 1) * size).take(size).collect_vec();
            let info = json!({ "page": page, "per_page": size, "count": shown.len(), "total_count": listed.len(), "total_pages": listed.len().div_ceil(size) });
            answered(StatusCode::OK, &json!({ "success": true, "errors": [], "messages": [], "result": shown, "result_info": info }))
        }
        ("GET", _) => objects.held.get(&place).map_or_else(|| failed(StatusCode::NOT_FOUND, 1_003, "not found"), done),
        ("DELETE", [.., "cfd_tunnel", _]) => objects.edit(&place, &json!({ "deleted_at": "2026-12-24T00:00:00Z" })).as_ref().map_or_else(|| failed(StatusCode::NOT_FOUND, 1_003, "not found"), done),
        ("DELETE", _) => objects.remove(&place).as_ref().map_or_else(|| failed(StatusCode::NOT_FOUND, 1_003, "not found"), done),
        _ => failed(StatusCode::NOT_FOUND, 7_003, "No route for that URI"),
    }
}

fn done(result: &Value) -> Reply { answered(StatusCode::OK, &json!({ "success": true, "errors": [], "messages": [], "result": result })) }

fn failed(status: StatusCode, code: u32, message: &str) -> Reply { answered(status, &json!({ "success": false, "errors": [{ "code": code, "message": message }], "messages": [], "result": null })) }
