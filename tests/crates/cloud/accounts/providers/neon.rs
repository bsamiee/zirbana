use core::iter;

use http::StatusCode;
use itertools::Itertools;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Answered, Call, Objects, array, at, found, json_reply, merged, page, text};
use crate::proxy::{Reply, reply};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Answered {
    let (method, path) = call.route();
    let path = path.get(2..).unwrap_or_default();
    let place = path.join("/");
    let document = |kind: &str| reply(StatusCode::OK, objects.template(kind).and_then(Value::as_str).unwrap_or_default().to_owned());
    match (method, path) {
        ("GET", []) if call.path == ["pricing.md"] => Ok(document("pricing")),
        ("GET", ["pg-extensions.md"]) => Ok(document("extensions")),
        ("GET", ["v2.json"]) => Ok(found(objects.template("specification").unwrap_or(&Value::Null))),
        _ if call.token() != "token" => Err(StatusCode::UNAUTHORIZED),
        ("GET", ["users", "me", kind @ "organizations"] | [kind @ "regions"]) => Ok(found(&json!({ (*kind): [objects.template(kind)] }))),
        ("GET", ["projects"]) if call.parameter("org_id").is_none() => Err(StatusCode::BAD_REQUEST),
        ("GET", ["projects"] | ["projects", _, "branches"]) => Ok(listed(objects, call, path)),
        ("GET", ["projects", project, "endpoints"] | ["projects", project, "branches", _, "endpoints"]) => {
            let is_selected = |compute: &&Value| path.get(3).is_none_or(|branch| compute["branch_id"] == **branch);
            let computes = objects.values(&format!("projects/{project}/endpoints")).filter(is_selected).collect_vec();
            Ok(found(&json!({ "endpoints": computes })))
        }
        ("GET", [.., "databases"]) => Ok(found(&json!({ "databases": objects.values(&place).collect_vec() }))),
        ("GET", ["projects", project, held @ .., role, "reveal_password"]) => {
            let is_stored = objects.get(&format!("projects/{project}")).ok_or(StatusCode::NOT_FOUND)?["store_passwords"] == true;
            is_stored.ok_or(StatusCode::PRECONDITION_FAILED)?;
            let present = objects.get(&format!("projects/{project}/{}/{role}", held.join("/"))).map(|role| role["password"].clone());
            Ok(found(&json!({ "password": present.unwrap_or_else(|| json!(format!("{role}-password"))) })))
        }
        ("POST", ["projects", project, "branches", branch, "roles", role, "reset_password"]) => {
            let (branch, password) = (format!("projects/{project}/branches/{branch}"), format!("{role}-{}", objects.next_id()));
            objects.get(&branch).ok_or(StatusCode::NOT_FOUND)?;
            objects.insert(&format!("{branch}/roles/{role}"), json!({ "name": role, "password": password }));
            let operations = [started(objects, project, "apply_config")];
            Ok(found(&json!({ "role": { "name": role, "password": password }, "operations": operations })))
        }
        ("POST", ["projects"]) => {
            let (stated, id) = (at(&call.body, "/project"), format!("quiet-sun-{}", objects.next_id()));
            objects.stock(&format!("projects/{id}"), stated);
            let branch = branched(objects, &id, &json!({ "name": "main", "default": true }));
            let compute = computed(objects, &id, &branch["id"], at(stated, "/default_endpoint_settings"));
            Ok(created(objects, &id, &branch, &[compute]))
        }
        ("POST", ["projects", project, "branches"]) => {
            let parent = objects.get(&format!("{place}/{}", text(&call.body, "/branch/parent_id"))).ok_or(StatusCode::NOT_FOUND)?;
            (!parent["expires_at"].is_string()).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
            let branch = branched(objects, project, at(&call.body, "/branch"));
            let computes = array(&call.body, "/endpoints").iter().map(|stated| computed(objects, project, &branch["id"], stated)).collect_vec();
            Ok(created(objects, project, &branch, &computes))
        }
        ("POST", ["projects", project, "endpoints"]) => {
            let stated = at(&call.body, "/endpoint");
            let compute = computed(objects, project, at(stated, "/branch_id"), stated);
            Ok(json_reply(StatusCode::CREATED, &json!({ "endpoint": compute, "operations": [started(objects, project, "start_compute")] })))
        }
        ("GET", ["projects", _] | ["projects", _, _, _]) => objects.get(&place).map(|held| found(&json!({ (kind_of(path)): held }))).ok_or(StatusCode::NOT_FOUND),
        ("PATCH", ["projects", project, ..]) => {
            let kind = kind_of(path);
            let changed = objects.edit(&place, &call.body[kind]).cloned().ok_or(StatusCode::NOT_FOUND)?;
            Ok(found(&json!({ (kind): changed, "operations": [started(objects, project, "apply_config")] })))
        }
        ("DELETE", ["projects", _]) => objects.remove(&place).map(|project| found(&json!({ "project": project }))).ok_or(StatusCode::NOT_FOUND),
        ("DELETE", ["projects", project, "endpoints", _]) => {
            let removed = objects.remove(&place).ok_or(StatusCode::NOT_FOUND)?;
            Ok(found(&json!({ "endpoint": removed, "operations": [started(objects, project, "suspend_compute")] })))
        }
        ("DELETE", ["projects", project, "branches", branch]) => {
            let Some(held) = objects.get(&place) else { return Ok(reply(StatusCode::NO_CONTENT, "")) };
            let is_parent = objects.values(&format!("projects/{project}/branches")).any(|other| other["parent_id"] == **branch);
            (held["default"] != true && !is_parent).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
            objects.resources.retain(|place, compute| !place.contains("/endpoints/") || compute["branch_id"] != **branch);
            let removed = objects.remove(&place);
            Ok(found(&json!({ "branch": removed, "operations": [started(objects, project, "delete_timeline")] })))
        }
        _ => Err(StatusCode::NOT_FOUND),
    }
}

fn listed(objects: &Objects, call: &Call, path: &[&str]) -> Reply {
    let (collection, limit) = (path.last().copied().unwrap_or_default(), call.parameter("limit").and_then(|limit| limit.parse().ok()).unwrap_or(10));
    let place = path.join("/");
    let is_selected = |row: &&Value| call.parameter("search").is_none_or(|part| ["name", "id"].iter().any(|field| row[*field].as_str().is_some_and(|text| text.contains(part))));
    let (rows, next) = page(call.parameter("cursor"), limit, objects.values(&place).filter(is_selected));
    let pagination = match collection {
        "projects" => json!({ "cursor": next.unwrap_or_else(|| "last".to_owned()) }),
        _ => json!({ "next": next }),
    };
    found(&json!({ (collection): rows, "pagination": pagination }))
}

fn branched(objects: &mut Objects, project: &str, stated: &Value) -> Value {
    let id = format!("br-small-term-{}", objects.next_id());
    let place = format!("projects/{project}/branches/{id}");
    objects.stock(&format!("{place}/databases/neondb"), &json!({ "branch_id": id }));
    objects.create(&place, &merged(stated.clone(), &json!({ "project_id": project })))
}

fn computed(objects: &mut Objects, project: &str, branch: &Value, stated: &Value) -> Value {
    let id = format!("ep-little-smoke-{}", objects.next_id());
    let own = json!({ "host": format!("{id}.eu-central-1.aws.neon.tech"), "project_id": project, "branch_id": branch });
    objects.create(&format!("projects/{project}/endpoints/{id}"), &merged(stated.clone(), &own))
}

fn created(objects: &mut Objects, project: &str, branch: &Value, computes: &[Value]) -> Reply {
    let operations = iter::chain(["create_branch"], computes.iter().map(|_| "start_compute")).map(|action| started(objects, project, action)).collect_vec();
    json_reply(StatusCode::CREATED, &json!({ "project": objects.get(&format!("projects/{project}")), "branch": branch, "endpoints": computes, "operations": operations }))
}

fn started(objects: &mut Objects, project: &str, action: &str) -> Value {
    let id = Uuid::from_u128(objects.next_id().into()).to_string();
    let operation = objects.create(&format!("projects/{project}/operations/{id}"), &json!({ "project_id": project, "action": action }));
    merged(operation, &json!({ "status": "running" }))
}

fn kind_of<'path>(path: &[&'path str]) -> &'path str {
    match path {
        [.., "branches", _] => "branch",
        [.., collection, _] => collection.trim_end_matches('s'),
        _ => "",
    }
}
