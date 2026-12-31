use http::StatusCode;
use http::header::{ETAG, HeaderValue, IF_MATCH};
use itertools::Itertools;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{Call, Objects, array, json_reply, merged, text};
use crate::proxy::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let path = path.get(1..).unwrap_or_default();
    let place = path.join("/");
    let is_overtaken = |known: &HeaderValue| objects.resources.get(&place).is_some_and(|held| *known != revision(held));
    match (method, path) {
        ("PUT" | "PATCH" | "DELETE", _) if call.headers.get(IF_MATCH).is_some_and(is_overtaken) => failed(StatusCode::PRECONDITION_FAILED),
        ("GET", ["operations"]) => done(&json!({ "running": objects.values("operations").collect_vec() })),
        ("GET", ["operations", _]) => done(objects.resources.get(&place).or_else(|| objects.template("operations")).unwrap_or(&Value::Null)),
        ("GET", ["profiles"]) => done(&json!([objects.template("profiles")])),
        ("GET", ["resources"]) => done(objects.resources.get(&place).or_else(|| objects.template("resources")).unwrap_or(&Value::Null)),
        ("GET", ["projects", _, "state"]) => done(objects.resources.get(&place).unwrap_or(&json!({ "resources": {} }))),
        ("GET", [.., collection]) if objects.template(collection).is_some() => {
            let is_whole = call.parameter("recursion").is_some();
            done(&json!(objects.rows(&place).map(|(path, _)| if is_whole { json!(resource(objects, path)) } else { json!(format!("/1.0/{path}")) }).collect_vec()))
        }
        ("GET", _) => resource(objects, &place).map_or_else(
            || failed(StatusCode::NOT_FOUND),
            |held| {
                let mut answer = done(&held);
                answer.headers_mut().insert(ETAG, revision(&held));
                answer
            },
        ),
        ("POST", [.., collection]) => {
            let number = objects.next_id();
            let (field, name) = if *collection == "images" { ("fingerprint", format!("{number:064x}")) } else { ("name", text(&call.body, "/name").to_owned()) };
            let held = format!("{place}/{name}");
            if objects.resources.contains_key(&held) {
                return failed(StatusCode::CONFLICT);
            }
            let born = json!({ (field): name, "created_at": format!("2026-12-24T00:{:02}:{:02}Z", number / 60, number % 60), "config": { "volatile.uuid": number.to_string() }, "expires_at": "0001-01-01T00:00:00Z" });
            objects.stock(collection, &held, &merged(call.body.clone(), &born));
            started(objects)
        }
        ("PUT", ["instances", name, "state"]) => {
            let status_code = if text(&call.body, "/action") == "stop" { 102 } else { 103 };
            if objects.edit(&format!("instances/{name}"), &json!({ "status_code": status_code })).is_some() { started(objects) } else { failed(StatusCode::NOT_FOUND) }
        }
        ("PUT", _) if objects.edit(&place, &cleared(&call.body)).is_some() => {
            objects.edit(&place, &call.body);
            started(objects)
        }
        ("PATCH", _) if objects.edit(&place, &call.body).is_some() => started(objects),
        ("DELETE", _) if objects.remove(&place).is_some() => started(objects),
        _ => failed(StatusCode::NOT_FOUND),
    }
}

fn resource(objects: &Objects, place: &str) -> Option<Value> {
    let snapshots = objects.values(&format!("{place}/snapshots")).collect_vec();
    let held = objects.resources.get(place)?;
    let inherited = ["config", "devices"].into_iter().filter_map(|field| Some((format!("expanded_{field}"), expanded(held, field)?)));
    let holders = array(held, "/used_by").iter().cloned().chain(users(objects, place)).unique_by(ToString::to_string).collect_vec();
    let derived = [("snapshots".to_owned(), json!(snapshots)), ("used_by".to_owned(), json!(holders))];
    Some(merged(held.clone(), &Value::Object(inherited.chain(derived).collect())))
}

fn expanded(held: &Value, field: &str) -> Option<Value> { Some(merged(held.get(format!("expanded_{field}"))?.clone(), &held[field])) }

fn users(objects: &Objects, place: &str) -> impl Iterator<Item = Value> {
    let volume = place.strip_prefix("storage-pools/").and_then(|volume| volume.split_once("/volumes/custom/"));
    objects.rows("instances").filter_map(move |(instance, held)| {
        let devices = expanded(held, "devices")?;
        let holds = devices.as_object()?.values().any(|device| volume == Some((text(device, "/pool"), text(device, "/source"))));
        holds.then(|| json!(format!("/1.0/{instance}")))
    })
}

fn cleared(stated: &Value) -> Value { Value::Object(stated.as_object().into_iter().flat_map(Map::keys).map(|field| (field.clone(), Value::Null)).collect()) }

fn revision(held: &Value) -> HeaderValue {
    let editable = ["architecture", "config", "devices", "description", "ephemeral", "profiles"].map(|field| &held[field]);
    Uuid::new_v5(&Uuid::NAMESPACE_OID, json!(editable).to_string().as_bytes()).as_u64_pair().0.into()
}

fn done(metadata: &Value) -> Reply { json_reply(StatusCode::OK, &json!({ "type": "sync", "metadata": metadata })) }

fn started(objects: &Objects) -> Reply { json_reply(StatusCode::ACCEPTED, &json!({ "type": "async", "metadata": objects.template("operations") })) }

fn failed(status: StatusCode) -> Reply { json_reply(status, &json!({ "type": "error", "error": status.canonical_reason(), "error_code": status.as_u16() })) }
