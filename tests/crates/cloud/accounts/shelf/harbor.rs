use http::StatusCode;
use itertools::Itertools;
use serde_json::json;

use super::{Call, Objects, json as answered, merged};
use crate::internet::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let place = path.join("/");
    let found = match (method, path.as_slice()) {
        ("GET", [kind]) => Some(json!(objects.within(kind).collect_vec())),
        ("GET", _) => objects.held.get(&place).cloned(),
        ("PUT", _) if objects.held.contains_key(&place) => return answered(StatusCode::CONFLICT, &json!({ "taken": place })),
        ("PUT", [kind, name]) => {
            let made = json!({ "name": name, "uid": objects.number() });
            objects.stock(kind, &place, &merged(call.body.clone(), &made));
            Some(made)
        }
        ("PATCH", _) => objects.edit(&place, &call.body),
        ("DELETE", _) => objects.remove(&place),
        _ => None,
    };
    found.map_or_else(|| answered(StatusCode::NOT_FOUND, &json!({ "missing": place })), |object| answered(StatusCode::OK, &object))
}
