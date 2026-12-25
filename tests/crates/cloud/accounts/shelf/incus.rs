use http::StatusCode;
use http::header::ETAG;
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Call, Objects, at, json as answered, merged};
use crate::internet::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let path = path.get(1..).unwrap_or_default();
    let place = path.iter().join("/");
    match (method, path) {
        ("GET", ["storage-pools"]) => done(&json!(["/1.0/storage-pools/default"])),
        ("GET", ["profiles"]) => done(&json!([objects.published("profiles")])),
        ("GET", ["operations"]) => done(&json!({})),
        ("GET", ["operations", _]) => done(&objects.published("operations")),
        ("GET", [.., "images" | "instances" | "custom" | "snapshots"]) => {
            let listed = objects.held.keys().filter(|held| held.rsplit_once('/').is_some_and(|(parent, _)| parent == place));
            done(&json!(listed.map(|held| whole(objects, held)).collect_vec()))
        }
        ("GET", _) => whole(objects, &place).map_or_else(|| failed(StatusCode::NOT_FOUND), |held| {
            let mut answer = done(&held);
            answer.headers_mut().insert(ETAG, "revision".parse().unwrap_or_else(|_| http::HeaderValue::from_static("0")));
            answer
        }),
        ("POST", [.., "images"]) => {
            let fingerprint = format!("{:064x}", objects.number());
            let captured = objects.like("images", &json!({ "fingerprint": fingerprint, "aliases": at(&call.body, "/aliases"), "properties": at(&call.body, "/properties") }));
            objects.hold(format!("{place}/{fingerprint}"), captured);
            started(objects)
        }
        ("POST", [.., collection]) => {
            let held = format!("{place}/{}", at(&call.body, "/name").as_str().unwrap_or_default());
            if objects.held.contains_key(&held) {
                return failed(StatusCode::CONFLICT);
            }
            let number = objects.number();
            let born = json!({ "created_at": format!("2026-12-24T00:00:{number:02}Z"), "config": { "volatile.uuid": number.to_string() }, "expires_at": "0001-01-01T00:00:00Z" });
            let object = objects.like(collection, &merged(call.body.clone(), &born));
            objects.hold(held, object);
            started(objects)
        }
        ("PUT" | "PATCH", _) => objects.edit(&place, &call.body).map_or_else(|| failed(StatusCode::NOT_FOUND), |_| started(objects)),
        ("DELETE", _) if objects.remove(&place).is_some() => started(objects),
        _ => failed(StatusCode::NOT_FOUND),
    }
}

fn whole(objects: &Objects, place: &str) -> Option<Value> {
    let snapshots = objects.within(&format!("{place}/snapshots")).collect_vec();
    objects.held.get(place).map(|held| merged(held.clone(), &json!({ "snapshots": snapshots })))
}

fn done(metadata: &Value) -> Reply { answered(StatusCode::OK, &json!({ "type": "sync", "status": "Success", "status_code": 200, "metadata": metadata })) }

fn started(objects: &Objects) -> Reply { answered(StatusCode::ACCEPTED, &json!({ "type": "async", "status": "Operation created", "status_code": 100, "metadata": objects.published("operations") })) }

fn failed(status: StatusCode) -> Reply { answered(status, &json!({ "type": "error", "error": status.canonical_reason(), "error_code": status.as_u16() })) }
