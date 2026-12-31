use http::StatusCode;
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Answered, Call, Objects, array, at, found, merged, text};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Answered {
    let (method, path) = call.route();
    let place = path.join("/");
    match (method, path.as_slice()) {
        ("GET", [.., kind @ ("catalog" | "data-centers" | "subscriptions")]) if objects.values(&place).next().is_none() => Ok(found(&json!([objects.template(kind)]))),
        ("GET", [.., "subscriptions" | "virtual-machines"]) => Ok(found(&json!(objects.values(&place).collect_vec()))),
        ("POST", [.., "virtual-machines"]) => {
            let (number, setup) = (objects.next_id(), at(&call.body, "/setup"));
            let subscription = json!({ "subscription_id": format!("subscription-{number}") });
            let installed = json!({ "hostname": setup["hostname"], "data_center_id": setup["data_center_id"] });
            let server = objects.create(&format!("{place}/{number}"), &merged(installed, &subscription));
            let order = merged(objects.template("order").cloned().unwrap_or_default(), &subscription);
            Ok(found(&json!({ "order": order, "virtual_machine": server })))
        }
        ("POST", [parent @ .., "setup"]) => {
            let installed = json!({ "state": "running", "hostname": at(&call.body, "/hostname"), "data_center_id": at(&call.body, "/data_center_id") });
            objects.edit(&parent.join("/"), &installed).map(found).ok_or(StatusCode::NOT_FOUND)
        }
        ("GET", [server @ .., "ongoing-action"]) => {
            let lock = &objects.get(&server.join("/")).ok_or(StatusCode::NOT_FOUND)?["actions_lock"];
            Ok(found(&json!({ "data": objects.get(&place).filter(|_| *lock == "locked"), "actions_lock": lock })))
        }
        ("POST", [parent @ .., kind @ "subscriptions", subscription, "upgrade"] | [parent @ .., kind @ "subscriptions", subscription, "upgrade", "estimate"]) => {
            let held = objects.get(&format!("{}/{kind}/{subscription}", parent.join("/"))).or_else(|| objects.template(kind)).ok_or(StatusCode::NOT_FOUND)?;
            let is_sold = array(held, "/upgrade_prices").iter().any(|offer| offer["item_price_id"] == call.body["item_price_id"]);
            is_sold.ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
            if path.ends_with(&["estimate"]) {
                return Ok(found(objects.template("estimate").unwrap_or(&Value::Null)));
            }
            let servers = objects.rows("api/vps/v1/virtual-machines").filter(|(_, server)| server["subscription_id"] == *subscription).map(|(place, _)| place.clone()).collect_vec();
            for server in servers {
                objects.edit(&server, &json!({ "plan": "KVM 4" }));
            }
            Ok(found(&merged(objects.template("order").cloned().unwrap_or_default(), &json!({ "subscription_id": subscription, "status": "completed" }))))
        }
        (_, [parent @ .., change @ ("hostname" | "recreate" | "start" | "stop")]) => {
            let stated = match *change {
                "hostname" => json!({ "hostname": at(&call.body, "/hostname") }),
                "recreate" => json!({ "hostname": "srv17923.hstgr.cloud" }),
                "start" => json!({ "state": "running" }),
                _ => json!({ "state": "stopped" }),
            };
            let server = parent.join("/");
            (objects.get(&server).ok_or(StatusCode::NOT_FOUND)?["actions_lock"] != "locked").ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
            objects.edit(&server, &stated);
            let id = objects.next_id();
            Ok(found(&objects.create(&format!("{server}/actions/{id}"), &json!({ "id": id, "name": change, "state": "success" }))))
        }
        ("GET", _) => objects.get(&place).map(found).ok_or(StatusCode::NOT_FOUND),
        ("DELETE", [parent @ .., kind @ "subscriptions", subscription, "auto-renewal", "disable"]) => {
            let ended = json!({ "id": subscription, "is_auto_renewed": false });
            let stocked = objects.edit(&format!("{}/{kind}/{subscription}", parent.join("/")), &ended).cloned();
            let ending = stocked.unwrap_or_else(|| {
                objects.publish(kind, &ended);
                objects.template(kind).cloned().unwrap_or_default()
            });
            let is_over = text(&ending, "/expires_at") < "2026";
            objects.resources.retain(|_, held| !is_over || held["subscription_id"] != *subscription);
            Ok(found(&ending))
        }
        _ => Err(StatusCode::NOT_FOUND),
    }
}
