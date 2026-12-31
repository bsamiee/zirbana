use http::StatusCode;
use http::header::{ETAG, HeaderValue, IF_MATCH};
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Answered, Call, Objects, found, text};
use crate::proxy::reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Answered {
    let (method, path) = call.route();
    let path = path.get(2..).unwrap_or_default();
    let place = path.join("/");
    let version = |policy: &Value| policy["version"].as_u64().unwrap_or_default();
    match (method, path) {
        ("GET", [.., "acl"]) => {
            let policy = objects.get(&place).ok_or(StatusCode::NOT_FOUND)?;
            let mut answer = reply(StatusCode::OK, text(policy, "/text").to_owned());
            answer.headers_mut().insert(ETAG, version(policy).into());
            Ok(answer)
        }
        ("POST", [.., "acl"]) => {
            let version = version(objects.get(&place).ok_or(StatusCode::NOT_FOUND)?);
            call.headers.get(IF_MATCH).is_none_or(|expected| *expected == HeaderValue::from(version)).ok_or(StatusCode::PRECONDITION_FAILED)?;
            let policy = json!({ "text": String::from_utf8_lossy(&call.content), "version": version + 1 });
            objects.insert(&place, policy);
            Ok(reply(StatusCode::OK, ""))
        }
        ("GET", [.., kind @ "settings"]) | ("POST", [.., "acl", kind @ "validate"]) => objects.template(kind).map(found).ok_or(StatusCode::NOT_FOUND),
        ("GET", [.., kind @ ("devices" | "keys")]) => Ok(found(&json!({ (*kind): objects.values(&place).collect_vec() }))),
        ("POST", [.., "keys"]) => {
            let id = objects.next_id();
            Ok(found(&objects.create(&format!("{place}/{id}"), &json!({ "description": call.body["description"] }))))
        }
        (_, ["device", id, field @ ..]) => {
            let end = format!("/devices/{id}");
            let device = objects.resources.keys().find(|held| held.ends_with(&end)).cloned().ok_or(StatusCode::NOT_FOUND)?;
            let changed = match (method, field) {
                ("GET", []) => objects.get(&device).cloned(),
                ("DELETE", []) => objects.remove(&device),
                ("POST", ["routes"]) => objects.edit(&device, &json!({ "enabledRoutes": call.body["routes"] })).cloned(),
                ("POST", ["authorized" | "name" | "tags"]) => objects.edit(&device, &call.body).cloned(),
                _ => None,
            };
            changed.as_ref().map(found).ok_or(StatusCode::NOT_FOUND)
        }
        ("DELETE", _) => objects.remove(&place).as_ref().map(found).ok_or(StatusCode::NOT_FOUND),
        _ => Err(StatusCode::NOT_FOUND),
    }
}
