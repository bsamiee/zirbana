use http::StatusCode;
use itertools::Itertools;
use serde_json::{Map, Value, json};

use super::{Answered, Call, Objects, at, found, text};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Answered {
    let operation = call.path.last().map_or("", String::as_str);
    let is_asked = |bucket: &&Value| ["bucketId", "bucketName"].iter().all(|field| [&Value::Null, &bucket[*field]].contains(&&call.body[*field]));
    match operation {
        "b2_list_buckets" => Ok(found(&json!({ "buckets": objects.values("buckets").filter(is_asked).collect_vec() }))),
        "b2_update_bucket" => {
            let held = objects.values("buckets").find(is_asked).cloned().ok_or(StatusCode::BAD_REQUEST)?;
            [&Value::Null, &held["revision"]].contains(&&call.body["ifRevisionIs"]).ok_or(StatusCode::CONFLICT)?;
            let lock = |stated: &str, name: &str| call.body.get(stated).unwrap_or_else(|| at(&held, "/fileLockConfiguration/value").get(name).unwrap_or(&Value::Null)).clone();
            let locks = json!({ "isFileLockEnabled": lock("fileLockEnabled", "isFileLockEnabled"), "defaultRetention": lock("defaultRetention", "defaultRetention") });
            let renewed = json!({ "revision": held["revision"].as_u64().unwrap_or_default() + 1, "fileLockConfiguration": { "isClientAuthorizedToRead": true, "value": locks } });
            let bucket = [&held, &call.body, &renewed].into_iter().filter_map(Value::as_object).flat_map(Map::iter).map(|(field, value)| (field.clone(), value.clone())).collect::<Value>();
            objects.insert(&format!("buckets/{}", text(&held, "/bucketName")), bucket.clone());
            Ok(found(&bucket))
        }
        _ => objects.template(operation).map(found).ok_or(StatusCode::NOT_FOUND),
    }
}
