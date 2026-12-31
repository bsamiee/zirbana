use core::iter;

use http::{StatusCode, header::AUTHORIZATION};
use itertools::Itertools;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Call, Objects, array, at, json_reply, merged, page, text};
use crate::proxy::{Reply, reply};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let path = path.get(2..).unwrap_or_default();
    let place = path.join("/");
    let missing = || failed(StatusCode::NOT_FOUND, "resource not found");
    let key = call.headers.get(AUTHORIZATION).and_then(|login| login.to_str().ok()?.strip_prefix("Bearer "));
    match (method, path) {
        ("GET", []) if call.path == ["pricing.md"] => reply(StatusCode::OK, objects.template("pricing").and_then(Value::as_str).unwrap_or_default().to_owned()),
        ("GET", ["pg-extensions.md"]) => reply(StatusCode::OK, objects.template("extensions").and_then(Value::as_str).unwrap_or_default().to_owned()),
        ("GET", ["v2.json"]) => json_reply(StatusCode::OK, objects.template("specification").unwrap_or(&Value::Null)),
        _ if key != Some("token") => failed(StatusCode::UNAUTHORIZED, "authentication failed"),
        ("GET", ["users", "me", "organizations"]) => json_reply(StatusCode::OK, &json!({ "organizations": [objects.template("organizations")] })),
        ("GET", ["regions"]) => json_reply(StatusCode::OK, &json!({ "regions": [objects.template("regions")] })),
        ("GET", ["projects", _, "operations", _]) => objects.resources.get(&place).map_or_else(missing, |operation| json_reply(StatusCode::OK, &json!({ "operation": operation }))),
        ("GET", ["projects"]) if call.parameter("org_id").is_none() => failed(StatusCode::BAD_REQUEST, "org_id is required"),
        ("GET", ["projects"] | ["projects", _, "branches"]) => listed(objects, call, path),
        ("GET", ["projects", project, "endpoints"] | ["projects", project, "branches", _, "endpoints"]) => {
            let is_selected = |compute: &&Value| path.get(3).is_none_or(|branch| compute["branch_id"] == **branch);
            let computes = objects.values(&format!("projects/{project}/endpoints")).filter(is_selected).collect_vec();
            json_reply(StatusCode::OK, &json!({ "endpoints": computes }))
        }
        ("GET", [.., "databases"]) => json_reply(StatusCode::OK, &json!({ "databases": objects.values(&place).collect_vec() })),
        ("GET", ["projects", project, .., role, "reveal_password"]) => match objects.resources.get(&format!("projects/{project}")).map(|project| project["store_passwords"] == true) {
            Some(true) => json_reply(StatusCode::OK, &json!({ "password": format!("{role}-password") })),
            Some(false) => failed(StatusCode::PRECONDITION_FAILED, "passwords storage is disabled for the project"),
            None => missing(),
        },
        ("POST", ["projects", project, .., role, "reset_password"]) => {
            let password = format!("{role}-{}", objects.next_id());
            let operations = [started(objects, project, "apply_config")];
            json_reply(StatusCode::OK, &json!({ "role": { "name": role, "password": password }, "operations": operations }))
        }
        ("POST", ["projects"]) => {
            let (stated, id) = (at(&call.body, "/project"), format!("quiet-sun-{}", objects.next_id()));
            let project = objects.instantiate("projects", &merged(stated.clone(), &json!({ "id": id })));
            objects.insert(format!("projects/{id}"), project);
            let branch = branched(objects, &id, &json!({ "name": "main", "default": true }), at(stated, "/branch/annotations"));
            let compute = computed(objects, &id, &branch, at(stated, "/default_endpoint_settings"));
            created(objects, &id, &branch, &[compute])
        }
        ("POST", ["projects", project, "branches"]) => {
            let parent = objects.resources.get(&format!("projects/{project}/branches/{}", text(&call.body, "/branch/parent_id"))).cloned();
            match parent {
                None => missing(),
                Some(parent) if at(&parent, "/expires_at").is_string() => failed(StatusCode::UNPROCESSABLE_ENTITY, "cannot create a child of a branch with an expiration timestamp"),
                Some(_) => {
                    let branch = branched(objects, project, at(&call.body, "/branch"), at(&call.body, "/annotation_value"));
                    let computes = array(&call.body, "/endpoints").iter().map(|stated| computed(objects, project, &branch, stated)).collect_vec();
                    created(objects, project, &branch, &computes)
                }
            }
        }
        ("POST", ["projects", project, "endpoints"]) => {
            let stated = at(&call.body, "/endpoint").clone();
            let compute = computed(objects, project, &json!({ "id": at(&stated, "/branch_id") }), &stated);
            json_reply(StatusCode::CREATED, &json!({ "endpoint": compute, "operations": [started(objects, project, "start_compute")] }))
        }
        ("GET", ["projects", _]) => objects.resources.get(&place).map_or_else(missing, |project| json_reply(StatusCode::OK, &json!({ "project": project }))),
        ("GET", ["projects", _, "branches", branch]) => {
            let marks = objects.resources.get(&format!("{place}/annotation")).cloned().unwrap_or_else(|| json!({}));
            let annotation = json!({ "object": { "type": "branch", "id": branch }, "value": marks });
            objects.resources.get(&place).map_or_else(missing, |branch| json_reply(StatusCode::OK, &json!({ "branch": branch, "annotation": annotation })))
        }
        ("PATCH", ["projects", project, ..]) => {
            let object = path.get(2).map_or("project", |collection| singular(collection));
            let Some(changed) = objects.edit(&place, at(&call.body, &format!("/{object}"))).cloned() else { return missing() };
            json_reply(StatusCode::OK, &json!({ (object): changed, "operations": [started(objects, project, "apply_config")] }))
        }
        ("DELETE", ["projects", _]) if !objects.resources.contains_key(&place) => missing(),
        ("DELETE", ["projects", _]) => {
            let removed = objects.remove(&place);
            json_reply(StatusCode::OK, &json!({ "project": removed }))
        }
        ("DELETE", ["projects", project, "endpoints", _]) if objects.resources.contains_key(&place) => {
            let removed = objects.remove(&place);
            json_reply(StatusCode::OK, &json!({ "endpoint": removed, "operations": [started(objects, project, "suspend_compute")] }))
        }
        ("DELETE", ["projects", project, "branches", branch]) => match objects.resources.get(&place) {
            None => reply(StatusCode::NO_CONTENT, ""),
            Some(root) if root["default"] == true => failed(StatusCode::UNPROCESSABLE_ENTITY, "cannot delete the root branch"),
            Some(_) if objects.values(&format!("projects/{project}/branches")).any(|other| other["parent_id"] == *branch) =>
                failed(StatusCode::UNPROCESSABLE_ENTITY, "cannot delete branch that has children"),
            Some(_) => {
                objects.resources.retain(|place, compute| !place.contains("/endpoints/") || compute["branch_id"] != *branch);
                let removed = objects.remove(&place);
                json_reply(StatusCode::OK, &json!({ "branch": removed, "operations": [started(objects, project, "delete_timeline")] }))
            }
        },
        _ => missing(),
    }
}

fn listed(objects: &Objects, call: &Call, path: &[&str]) -> Reply {
    let (collection, limit) = (path.last().copied().unwrap_or_default(), call.parameter("limit").and_then(|limit| limit.parse().ok()).unwrap_or(10));
    let place = path.join("/");
    let is_selected = |row: &&Value| call.parameter("search").is_none_or(|part| ["name", "id"].iter().any(|field| row[*field].as_str().is_some_and(|text| text.contains(part))));
    let (rows, next) = page(call.parameter("cursor"), limit, objects.values(&place).filter(is_selected));
    let annotations = rows.iter().filter_map(|row| {
        let id = row["id"].as_str()?;
        Some((id.to_owned(), json!({ "object": { "type": "branch", "id": id }, "value": objects.resources.get(&format!("{place}/{id}/annotation"))? })))
    });
    let pagination = match collection {
        "projects" => json!({ "cursor": next.map_or_else(|| "last".to_owned(), |next| next.to_string()) }),
        _ => json!({ "next": next.map(|next| next.to_string()) }),
    };
    json_reply(StatusCode::OK, &json!({ (collection): rows, "annotations": annotations.collect::<Value>(), "pagination": pagination }))
}

fn branched(objects: &mut Objects, project: &str, stated: &Value, annotation: &Value) -> Value {
    let id = format!("br-small-term-{}", objects.next_id());
    let branch = objects.instantiate("branches", &merged(stated.clone(), &json!({ "id": id, "project_id": project })));
    let place = format!("projects/{project}/branches/{id}");
    let database = objects.instantiate("databases", &json!({ "branch_id": id }));
    objects.insert(format!("{place}/databases/neondb"), database);
    objects.resources.extend(annotation.is_object().then(|| (format!("{place}/annotation"), annotation.clone())));
    objects.insert(place, branch.clone());
    branch
}

fn computed(objects: &mut Objects, project: &str, branch: &Value, stated: &Value) -> Value {
    let id = format!("ep-little-smoke-{}", objects.next_id());
    let own = json!({ "id": id, "host": format!("{id}.eu-central-1.aws.neon.tech"), "project_id": project, "branch_id": branch["id"] });
    let compute = objects.instantiate("endpoints", &merged(stated.clone(), &own));
    objects.insert(format!("projects/{project}/endpoints/{id}"), compute.clone());
    compute
}

fn created(objects: &mut Objects, project: &str, branch: &Value, computes: &[Value]) -> Reply {
    let operations = iter::chain(["create_branch"], computes.iter().map(|_| "start_compute")).map(|action| started(objects, project, action)).collect_vec();
    json_reply(StatusCode::CREATED, &json!({ "project": objects.resources.get(&format!("projects/{project}")), "branch": branch, "endpoints": computes, "operations": operations }))
}

fn started(objects: &mut Objects, project: &str, action: &str) -> Value {
    let id = Uuid::from_u128(objects.next_id().into()).to_string();
    let operation = objects.instantiate("operations", &json!({ "id": id, "project_id": project, "action": action }));
    objects.insert(format!("projects/{project}/operations/{id}"), operation.clone());
    merged(operation, &json!({ "status": "running" }))
}

fn singular(collection: &str) -> &str {
    match collection {
        "branches" => "branch",
        _ => collection.strip_suffix('s').unwrap_or(collection),
    }
}

fn failed(status: StatusCode, message: &str) -> Reply { json_reply(status, &json!({ "code": "", "message": message, "request_id": "9b6b0a4e" })) }
