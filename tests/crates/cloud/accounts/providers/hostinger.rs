use http::StatusCode;
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Call, Objects, at, json_reply, text};
use crate::proxy::Reply;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let place = path.join("/");
    let missing = || json_reply(StatusCode::NOT_FOUND, &json!({ "error": "[VPS:404] Virtual machine not found", "correlation_id": "26a91bd9-f8c8-4a83-9df9-83e23d696fe3" }));
    match (method, path.as_slice()) {
        ("GET", [.., kind @ ("catalog" | "data-centers")]) => json_reply(StatusCode::OK, &json!([objects.template(kind)])),
        ("GET", [.., kind @ "subscriptions"]) => {
            let stocked = objects.values(&place).cloned().collect_vec();
            json_reply(StatusCode::OK, &if stocked.is_empty() { json!([objects.template(kind)]) } else { json!(stocked) })
        }
        ("POST", [.., kind @ "virtual-machines"]) => {
            let number = objects.next_id();
            let subscription = format!("subscription-{number}");
            let setup = at(&call.body, "/setup");
            let server = objects.instantiate(kind, &json!({ "id": number, "subscription_id": subscription, "hostname": setup["hostname"], "data_center_id": setup["data_center_id"] }));
            objects.insert(format!("{place}/{number}"), server.clone());
            json_reply(StatusCode::OK, &json!({ "order": objects.instantiate("order", &json!({ "subscription_id": subscription })), "virtual_machine": server }))
        }
        ("POST", [parent @ .., "setup"]) => {
            let installed = json!({ "state": "running", "hostname": at(&call.body, "/hostname"), "data_center_id": at(&call.body, "/data_center_id") });
            objects.edit(&parent.join("/"), &installed).map_or_else(missing, |server| json_reply(StatusCode::OK, server))
        }
        ("GET", [server @ .., "ongoing-action"]) => objects.get(&server.join("/")).map_or_else(missing, |held| {
            let action = objects.get(&place).filter(|_| held["actions_lock"] == "locked");
            json_reply(StatusCode::OK, &json!({ "data": action, "actions_lock": held["actions_lock"] }))
        }),
        (_, [parent @ .., change @ ("hostname" | "recreate" | "start" | "stop")]) => {
            let stated = match *change {
                "hostname" => json!({ "hostname": at(&call.body, "/hostname") }),
                "recreate" => json!({ "hostname": "srv17923.hstgr.cloud" }),
                "start" => json!({ "state": "running" }),
                _ => json!({ "state": "stopped" }),
            };
            let server = parent.join("/");
            if objects.get(&server).is_some_and(|held| held["actions_lock"] == "locked") {
                let status = objects.template("lockedStatus").and_then(Value::as_u64).and_then(|status| StatusCode::from_u16(status.try_into().ok()?).ok());
                return json_reply(status.unwrap_or(StatusCode::UNPROCESSABLE_ENTITY), &json!({ "message": "The virtual machine is locked", "errors": {} }));
            }
            let id = objects.next_id();
            let action = json!({ "id": id, "name": change, "state": "success" });
            objects.insert(format!("{server}/actions/{id}"), action.clone());
            objects.edit(&server, &stated).map_or_else(missing, |_| json_reply(StatusCode::OK, &action))
        }
        ("GET", [.., "virtual-machines"]) => json_reply(StatusCode::OK, &json!(objects.values(&place).collect_vec())),
        ("GET", _) => objects.resources.get(&place).map_or_else(missing, |held| json_reply(StatusCode::OK, held)),
        ("DELETE", [parent @ .., kind @ "subscriptions", subscription, "auto-renewal", "disable"]) => {
            let ended = json!({ "id": subscription, "is_auto_renewed": false });
            let stocked = objects.edit(&format!("{}/{kind}/{subscription}", parent.join("/")), &ended).cloned();
            let ending = stocked.unwrap_or_else(|| {
                objects.publish(kind, &ended);
                objects.template(kind).cloned().unwrap_or_default()
            });
            let is_over = text(&ending, "/expires_at") < "2026";
            objects.resources.retain(|_, held| !is_over || held["subscription_id"] != *subscription);
            json_reply(StatusCode::OK, &ending)
        }
        _ => missing(),
    }
}
