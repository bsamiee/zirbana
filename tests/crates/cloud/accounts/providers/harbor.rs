use http::StatusCode;
use itertools::Itertools;
use serde_json::json;

use super::{Call, Objects, json_reply, merged};
use crate::proxy::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let place = path.join("/");
    let found = match (method, path.as_slice()) {
        ("GET", [kind]) => Some(json!(objects.values(kind).collect_vec())),
        ("GET", _) => objects.resources.get(&place).cloned(),
        ("PUT", _) if objects.resources.contains_key(&place) => return json_reply(StatusCode::CONFLICT, &json!({ "taken": place })),
        ("PUT", [kind, name]) => {
            let made = json!({ "name": name, "uid": objects.next_id() });
            objects.stock(kind, &place, &merged(call.body.clone(), &made));
            Some(made)
        }
        ("PATCH", _) => objects.edit(&place, &call.body).cloned(),
        ("DELETE", _) => objects.remove(&place),
        _ => None,
    };
    found.map_or_else(|| json_reply(StatusCode::NOT_FOUND, &json!({ "missing": place })), |object| json_reply(StatusCode::OK, &object))
}
