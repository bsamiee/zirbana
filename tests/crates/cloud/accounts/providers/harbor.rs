use http::StatusCode;
use itertools::Itertools;
use serde_json::json;

use super::{Answered, Call, Objects, found, merged};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Answered {
    let (method, path) = call.route();
    let place = path.join("/");
    let held = match (method, path.as_slice()) {
        ("GET", [kind]) => Some(json!(objects.values(kind).collect_vec())),
        ("GET", _) => objects.get(&place).cloned(),
        ("PUT", _) if objects.get(&place).is_some() => return Err(StatusCode::CONFLICT),
        ("PUT", _) => {
            let made = json!({ "uid": objects.next_id() });
            Some(objects.create(&place, &merged(call.body.clone(), &made)))
        }
        ("PATCH", _) => objects.edit(&place, &call.body).cloned(),
        _ => objects.remove(&place),
    };
    held.as_ref().map(found).ok_or(StatusCode::NOT_FOUND)
}
