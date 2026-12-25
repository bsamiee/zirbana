use http::StatusCode;
use itertools::Itertools;
use serde_json::json;

use super::{Call, Objects, at, json as answered, merged};
use crate::internet::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let place = path.iter().join("/");
    let missing = || answered(StatusCode::NOT_FOUND, &json!({ "error": "[VPS:404] Virtual machine not found", "correlation_id": "26a91bd9-f8c8-4a83-9df9-83e23d696fe3" }));
    match (method, path.as_slice()) {
        ("GET", [.., kind @ ("catalog" | "subscriptions")]) => answered(StatusCode::OK, &json!([objects.published(kind)])),
        ("POST", [.., kind @ "virtual-machines"]) => {
            let number = objects.number();
            let subscription = format!("subscription-{number}");
            let setup = at(&call.body, "/setup");
            let server = objects.like(kind, &json!({ "id": number, "subscription_id": subscription, "hostname": setup["hostname"], "data_center_id": setup["data_center_id"] }));
            objects.hold(format!("{place}/{number}"), server.clone());
            answered(StatusCode::OK, &json!({ "order": merged(objects.published("order"), &json!({ "subscription_id": subscription })), "virtual_machine": server }))
        }
        ("GET", [.., "virtual-machines"]) => answered(StatusCode::OK, &json!(objects.within(&place).collect_vec())),
        ("GET", _) => objects.held.get(&place).map_or_else(missing, |held| answered(StatusCode::OK, held)),
        ("DELETE", [.., "subscriptions", subscription, "auto-renewal", "disable"]) => {
            objects.held.retain(|_, held| held["subscription_id"] != *subscription);
            answered(StatusCode::OK, &merged(objects.published("subscriptions"), &json!({ "id": subscription, "is_auto_renewed": false })))
        }
        _ => missing(),
    }
}
