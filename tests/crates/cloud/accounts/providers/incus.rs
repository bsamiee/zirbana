use http::{HeaderValue, StatusCode, header::ETAG};
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Call, Objects, json_reply, merged, text};
use crate::proxy::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let path = path.get(1..).unwrap_or_default();
    let place = path.join("/");
    match (method, path) {
        ("GET", ["operations"]) => done(&json!({})),
        ("GET", ["operations", _]) => done(objects.template("operations").unwrap_or(&Value::Null)),
        ("GET", ["profiles"]) => done(&json!([objects.template("profiles")])),
        ("GET", [.., collection]) if objects.template(collection).is_some() => done(&json!(objects.rows(&place).map(|(held, _)| resource(objects, held)).collect_vec())),
        ("GET", _) => resource(objects, &place).map_or_else(
            || failed(StatusCode::NOT_FOUND),
            |held| {
                let mut answer = done(&held);
                answer.headers_mut().insert(ETAG, HeaderValue::from_static("revision"));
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
            let born = json!({ (field): name, "created_at": format!("2026-12-24T00:00:{number:02}Z"), "config": { "volatile.uuid": number.to_string() }, "expires_at": "0001-01-01T00:00:00Z" });
            objects.stock(collection, &held, &merged(call.body.clone(), &born));
            started(objects)
        }
        ("PUT" | "PATCH", _) if objects.edit(&place, &call.body).is_some() => started(objects),
        ("DELETE", _) if objects.remove(&place).is_some() => started(objects),
        _ => failed(StatusCode::NOT_FOUND),
    }
}

fn resource(objects: &Objects, place: &str) -> Option<Value> {
    let snapshots = objects.values(&format!("{place}/snapshots")).collect_vec();
    objects.resources.get(place).map(|held| merged(held.clone(), &json!({ "snapshots": snapshots })))
}

fn done(metadata: &Value) -> Reply { json_reply(StatusCode::OK, &json!({ "type": "sync", "metadata": metadata })) }

fn started(objects: &Objects) -> Reply { json_reply(StatusCode::ACCEPTED, &json!({ "type": "async", "metadata": objects.template("operations") })) }

fn failed(status: StatusCode) -> Reply { json_reply(status, &json!({ "type": "error", "error": status.canonical_reason(), "error_code": status.as_u16() })) }
