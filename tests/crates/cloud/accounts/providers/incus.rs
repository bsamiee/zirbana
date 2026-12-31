use http::StatusCode;
use http::header::{ETAG, HeaderValue, IF_MATCH};
use itertools::Itertools;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{Answered, Call, Objects, array, found, json_reply, merged, text};
use crate::proxy::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Answered {
    let (method, path) = call.route();
    let path = path.get(1..).unwrap_or_default();
    let place = path.join("/");
    let is_overtaken = |known: &HeaderValue| objects.get(&place).is_some_and(|held| *known != revision(held));
    match (method, path) {
        ("PUT" | "PATCH" | "DELETE", _) if call.headers.get(IF_MATCH).is_some_and(is_overtaken) => Err(StatusCode::PRECONDITION_FAILED),
        ("GET", ["operations"]) => Ok(done(&json!({ "running": objects.values("operations").collect_vec() }))),
        ("GET", [kind @ "operations", _] | [kind @ "resources"]) => Ok(done(objects.get(&place).or_else(|| objects.template(kind)).unwrap_or(&Value::Null))),
        ("GET", ["profiles"]) => Ok(done(&json!([objects.template("profiles")]))),
        ("GET", ["projects", _, "state"]) => Ok(done(objects.get(&place).unwrap_or(&json!({ "resources": {} })))),
        ("GET", [.., collection]) if objects.template(collection).is_some() => {
            let is_whole = call.parameter("recursion").is_some();
            Ok(done(&objects.rows(&place).map(|(path, _)| if is_whole { json!(resource(objects, path)) } else { json!(format!("/1.0/{path}")) }).collect()))
        }
        ("GET", _) => {
            let held = resource(objects, &place).ok_or(StatusCode::NOT_FOUND)?;
            let mut answer = done(&held);
            answer.headers_mut().insert(ETAG, revision(&held));
            Ok(answer)
        }
        ("POST", [.., collection]) if objects.template(collection).is_some() => {
            let number = objects.next_id();
            let held = if *collection == "images" { format!("{place}/{number:064x}") } else { format!("{place}/{}", text(&call.body, "/name")) };
            objects.get(&held).is_none().ok_or(StatusCode::CONFLICT)?;
            let source = format!("instances/{}", text(&call.body, "/source/name").replace('/', "/snapshots/"));
            (*collection != "images" || objects.get(&source).is_some()).ok_or(StatusCode::NOT_FOUND)?;
            let born =
                json!({ "created_at": format!("2026-12-24T00:{:02}:{:02}Z", number / 60, number % 60), "config": { "volatile.uuid": number.to_string() }, "expires_at": "0001-01-01T00:00:00Z" });
            objects.stock(&held, &merged(call.body.clone(), &born));
            Ok(started(objects))
        }
        ("PUT", ["instances", name, "state"]) => {
            let status_code = match text(&call.body, "/action") {
                "stop" => 102,
                "restart" | "start" | "unfreeze" => 103,
                "freeze" => 110,
                _ => return Err(StatusCode::BAD_REQUEST),
            };
            objects.edit(&format!("instances/{name}"), &json!({ "status_code": status_code })).ok_or(StatusCode::NOT_FOUND)?;
            Ok(started(objects))
        }
        ("PUT" | "PATCH", _) => {
            if method == "PUT" {
                objects.edit(&place, &cleared(&call.body));
            }
            objects.edit(&place, &call.body).ok_or(StatusCode::NOT_FOUND)?;
            Ok(started(objects))
        }
        ("DELETE", _) => objects.remove(&place).map(|_| started(objects)).ok_or(StatusCode::NOT_FOUND),
        _ => Err(StatusCode::NOT_FOUND),
    }
}

fn resource(objects: &Objects, place: &str) -> Option<Value> {
    let snapshots = objects.values(&format!("{place}/snapshots")).collect_vec();
    let held = objects.get(place)?;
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

fn done(metadata: &Value) -> Reply { found(&json!({ "type": "sync", "metadata": metadata })) }

fn started(objects: &Objects) -> Reply { json_reply(StatusCode::ACCEPTED, &json!({ "type": "async", "metadata": objects.template("operations") })) }
