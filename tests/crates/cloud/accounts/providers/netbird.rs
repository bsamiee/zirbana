use http::StatusCode;
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Answered, Call, Objects, array, found, merged, text};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Answered {
    const RETAINED: [&str; 4] = ["name", "ssh_enabled", "login_expiration_enabled", "inactivity_expiration_enabled"];
    let (method, path) = call.route();
    let path = path.get(1..).unwrap_or_default();
    let place = path.join("/");
    let all = |objects: &Objects, kind: &str| objects.resources.iter().filter(|(held, _)| kind_of(held) == kind).map(|(held, object)| shown(objects, held, object)).collect_vec();
    match (method, path) {
        ("GET", ["networks", kind @ ("routers" | "resources")]) => Ok(found(&json!(all(objects, kind)))),
        ("GET", [.., kind]) => {
            let rows = objects.rows(&place).map(|(held, object)| shown(objects, held, object)).collect_vec();
            match objects.get(&place) {
                Some(object) => Ok(found(&shown(objects, &place, object))),
                None if rows.is_empty() && objects.template(kind).is_none() => Err(StatusCode::NOT_FOUND),
                None => Ok(found(&json!(rows))),
            }
        }
        ("POST", [.., kind]) => {
            let is_taken = *kind == "resources" && all(objects, kind).iter().any(|resource| resource["name"] == call.body["name"]);
            (!is_taken).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
            let held = format!("{place}/{}", objects.next_id());
            let made = objects.create(&held, &call.body);
            Ok(found(&shown(objects, &held, &made)))
        }
        ("PUT", ["peers", _]) => {
            let peer = objects.get(&place).ok_or(StatusCode::NOT_FOUND)?;
            RETAINED.iter().all(|setting| peer[*setting] == call.body[*setting]).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
            objects.edit(&place, &json!({ "approval_required": call.body["approval_required"] })).map(found).ok_or(StatusCode::NOT_FOUND)
        }
        ("PUT", ["groups", _]) => {
            let peers = array(&call.body, "/peers");
            peers.iter().all(|peer| objects.get(&format!("peers/{}", peer.as_str().unwrap_or_default())).is_some()).ok_or(StatusCode::NOT_FOUND)?;
            let peers = peers.iter().map(|peer| json!({ "id": peer })).collect_vec();
            objects.edit(&place, &json!({ "name": call.body["name"], "peers": peers })).map(found).ok_or(StatusCode::NOT_FOUND)
        }
        ("PUT", ["routes", _]) if !call.body["domains"].is_null() => Err(StatusCode::UNPROCESSABLE_ENTITY),
        ("PUT", [.., id]) => {
            objects.get(&place).ok_or(StatusCode::NOT_FOUND)?;
            array(&call.body, "/groups").iter().all(Value::is_string).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
            let object = merged(call.body.clone(), &json!({ "id": id }));
            objects.insert(&place, object.clone());
            Ok(found(&object))
        }
        ("DELETE", ["peers", peer]) if all(objects, "routers").iter().any(|router| router["peer"] == **peer) => Err(StatusCode::PRECONDITION_FAILED),
        ("DELETE", ["groups", group]) if all(objects, "setup-keys").iter().any(|key| array(key, "/auto_groups").iter().any(|assigned| assigned == *group)) => Err(StatusCode::BAD_REQUEST),
        ("DELETE", _) => objects.remove(&place).map(|_| found(&json!({}))).ok_or(StatusCode::NOT_FOUND),
        _ => Err(StatusCode::NOT_FOUND),
    }
}

fn shown(objects: &Objects, place: &str, object: &Value) -> Value {
    let within = |kind: &str| objects.values(&format!("{place}/{kind}")).map(|record| record["id"].clone()).collect_vec();
    let references = match kind_of(place) {
        "groups" => json!({ "peers": array(object, "/peers").iter().filter(|peer| objects.get(&format!("peers/{}", text(peer, "/id"))).is_some()).collect_vec() }),
        "networks" => json!({ "routers": within("routers"), "resources": within("resources") }),
        "peers" => {
            let groups = objects.values("groups").filter(|group| array(group, "/peers").iter().any(|peer| peer["id"] == object["id"]));
            json!({ "groups": groups.map(|group| json!({ "id": group["id"], "name": group["name"] })).collect_vec() })
        }
        "resources" => json!({ "groups": array(object, "/groups").iter().map(|group| json!({ "id": group })).collect_vec() }),
        _ => json!({}),
    };
    merged(object.clone(), &references)
}

fn kind_of(place: &str) -> &str { place.rsplit('/').nth(1).unwrap_or_default() }
