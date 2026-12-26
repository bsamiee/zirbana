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
            let written = json!({ "config": at(&call.body, "/config"), "source": "cloudflare", "version": at(configuration(), "/version").as_u64().map(|version| version + 1) });
            objects.insert(place, written.clone());
            done(&written)
        }
        ("GET", [.., "token"]) => done(&json!("eyJhIjoiNWFiNGU5Z")),
        ("DELETE", [.., "connections"]) => done(&Value::Null),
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
        ("POST", ["zones", zone, "dns_records", "batch"]) => {
            let records = format!("zones/{zone}/dns_records");
            let rows = |field: &str| array(&call.body, field).iter();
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
            let object = merged(objects.instantiate(collection, &call.body), &json!({ "id": id }));
            objects.insert(format!("{place}/{id}"), object.clone());
            done(&object)
        }
        ("GET", [.., collection @ ("zones" | "cfd_tunnel" | "dns_records" | "accounts")]) => {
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
