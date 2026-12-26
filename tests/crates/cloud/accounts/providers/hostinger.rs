use http::StatusCode;
use itertools::Itertools;
use serde_json::json;

use super::{Call, Objects, at, json_reply, text};
use crate::proxy::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let place = path.join("/");
    let missing = || json_reply(StatusCode::NOT_FOUND, &json!({ "error": "[VPS:404] Virtual machine not found", "correlation_id": "26a91bd9-f8c8-4a83-9df9-83e23d696fe3" }));
    match (method, path.as_slice()) {
        ("GET", [.., kind @ ("catalog" | "subscriptions")]) => json_reply(StatusCode::OK, &json!([objects.template(kind)])),
        ("POST", [.., kind @ "virtual-machines"]) => {
            let number = objects.next_id();
            let subscription = format!("subscription-{number}");
            let setup = at(&call.body, "/setup");
            let server = objects.instantiate(kind, &json!({ "id": number, "subscription_id": subscription, "hostname": setup["hostname"], "data_center_id": setup["data_center_id"] }));
            objects.insert(format!("{place}/{number}"), server.clone());
            json_reply(StatusCode::OK, &json!({ "order": objects.instantiate("order", &json!({ "subscription_id": subscription })), "virtual_machine": server }))
        }
        ("GET", [.., "virtual-machines"]) => json_reply(StatusCode::OK, &json!(objects.values(&place).collect_vec())),
        ("GET", _) => objects.resources.get(&place).map_or_else(missing, |held| json_reply(StatusCode::OK, held)),
        ("DELETE", [.., kind @ "subscriptions", subscription, "auto-renewal", "disable"]) => {
            objects.publish(kind, &json!({ "id": subscription, "is_auto_renewed": false }));
            let ending = objects.template(kind).cloned().unwrap_or_default();
            let is_over = text(&ending, "/expires_at") < "2026";
            objects.resources.retain(|_, held| !is_over || held["subscription_id"] != *subscription);
            json_reply(StatusCode::OK, &ending)
        }
        _ => missing(),
    }
}
