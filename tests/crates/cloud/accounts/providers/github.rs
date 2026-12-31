use http::header::{AUTHORIZATION, LINK, LOCATION};
use http::{HeaderValue, StatusCode};
use itertools::Itertools;
use serde_json::{Value, json};
use url::form_urlencoded::Serializer;

use super::{Answered, Call, Objects, found, json_reply, merged, text};
use crate::proxy::Reply;

// --- [VALUES] --------------------------------------------------------------------------

const API: &str = "https://api.github.com";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Objects {
    pub fn history(&self, collection: &str) -> Vec<&Value> { self.values(collection).sorted_by_key(|held| held["id"].as_u64()).collect() }

    fn append(&mut self, collection: &str, stated: &Value) -> Value {
        let id = self.next_id() + 1_000;
        self.create(&format!("{collection}/{id}"), stated)
    }

    fn end_deployments_before(&mut self, deployments: &str, id: &str) {
        let environment = self.get(&format!("{deployments}/{id}")).map(|held| held["environment"].clone());
        let earlier = self.history(deployments).into_iter().take_while(|held| held["id"].as_u64() != id.parse::<u64>().ok());
        let ending = earlier.filter(|held| Some(&held["environment"]) == environment.as_ref() && held["transient_environment"] != true && held["production_environment"] != true);
        let statuses = ending.map(|held| format!("{deployments}/{}/statuses", held["id"])).filter(|statuses| self.history(statuses).last().is_some_and(|latest| latest["state"] == "success"));
        for statuses in statuses.collect_vec() {
            self.append(&statuses, &json!({ "state": "inactive" }));
        }
    }
}

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Answered {
    let (method, path) = call.route();
    let place = path.join("/");
    let login = call.headers.get(AUTHORIZATION).map(HeaderValue::as_bytes);
    let (repository, subject) = match path.as_slice() {
        ["repos", owner, name] => (objects.values("repositories").find(|held| held["full_name"] == format!("{owner}/{name}")).or_else(|| objects.get(&place)), &[][..]),
        ["repositories", id, subject @ ..] => (objects.get(&format!("repositories/{id}")), subject),
        _ => (None, &[][..]),
    };
    let repository = repository.filter(|held| login.is_some() || method == "GET" && held["private"] != true).cloned().unwrap_or_default();
    let home = format!("repositories/{}", repository["id"]);
    match (method, subject) {
        _ if call.headers.get("x-github-api-version").is_none_or(|version| version != "2026-03-10") => Err(StatusCode::BAD_REQUEST),
        _ if login.is_some_and(|login| !login.starts_with(b"Bearer ghs_")) => Err(StatusCode::UNAUTHORIZED),
        _ if repository.is_null() => Err(StatusCode::NOT_FOUND),
        ("GET", []) if repository["full_name"].is_null() => {
            let mut moved = json_reply(StatusCode::MOVED_PERMANENTLY, &json!({ "message": "Moved Permanently", "url": format!("{API}/{home}"), "documentation_url": "https://docs.github.com/rest" }));
            moved.headers_mut().extend(HeaderValue::from_str(&format!("{API}/{home}")).map(|address| (LOCATION, address)));
            Ok(moved)
        }
        ("GET", []) => Ok(found(&repository)),
        ("GET", ["actions", "runs", run, "attempts", attempt]) => {
            let attempted = json!({ "run_attempt": attempt.parse::<u64>().ok() });
            objects.get(&format!("{home}/actions/runs/{run}")).map(|held| found(&merged(held.clone(), &attempted))).ok_or(StatusCode::NOT_FOUND)
        }
        ("POST", ["deployments"]) if call.body["auto_merge"] != false || call.body["required_contexts"] != json!([]) => Err(StatusCode::CONFLICT),
        ("POST", ["statuses", _] | ["deployments", _, "statuses"]) if !is_status(subject, &call.body) => Err(StatusCode::UNPROCESSABLE_ENTITY),
        ("POST", ["deployments"]) => {
            let derived = json!({ "sha": call.body["ref"], "production_environment": call.body["environment"] == "production" });
            Ok(json_reply(StatusCode::CREATED, &objects.append(&place, &merged(derived, &call.body))))
        }
        ("POST", ["deployments", id, "statuses"]) => {
            objects.get(&format!("{home}/deployments/{id}")).ok_or(StatusCode::NOT_FOUND)?;
            let created = objects.append(&place, &call.body);
            if created["state"] == "success" {
                objects.end_deployments_before(&format!("{home}/deployments"), id);
            }
            Ok(json_reply(StatusCode::CREATED, &created))
        }
        ("POST", ["issues", _, "comments"]) => Ok(json_reply(StatusCode::CREATED, &objects.append(&place, &call.body))),
        ("POST", ["statuses", sha]) => Ok(json_reply(StatusCode::CREATED, &objects.append(&format!("{home}/commits/{sha}/statuses"), &call.body))),
        ("POST", ["check-runs"]) => Ok(json_reply(StatusCode::CREATED, &objects.append(&format!("{home}/commits/{}/check-runs", text(&call.body, "/head_sha")), &call.body))),
        ("PATCH", ["issues", kind @ "comments", id] | [kind @ "check-runs", id]) => {
            let held = objects.resources.keys().find(|held| held.starts_with(&home) && held.ends_with(&format!("/{kind}/{id}"))).cloned();
            held.and_then(|held| objects.edit(&held, &call.body)).map(found).ok_or(StatusCode::NOT_FOUND)
        }
        ("GET", [.., "comments" | "commits" | "check-runs" | "deployments" | "pulls" | "statuses"]) => Ok(listed(objects, call, &place)),
        ("GET", _) => objects.get(&place).map(found).ok_or(StatusCode::NOT_FOUND),
        _ => Err(StatusCode::NOT_FOUND),
    }
}

fn is_status(subject: &[&str], status: &Value) -> bool {
    let is_state = matches!((subject, text(status, "/state")), (_, "error" | "failure" | "pending" | "success") | (["deployments", ..], "inactive" | "in_progress" | "queued"));
    is_state && text(status, "/description").chars().count() <= 140
}

fn listed(objects: &mut Objects, call: &Call, place: &str) -> Reply {
    let lag = objects.template("lag").and_then(Value::as_u64).filter(|lag| *lag > 0 && objects.values(place).next().is_some());
    lag.into_iter().for_each(|lag| objects.publish("lag", &json!(lag - 1)));
    let (is_check, is_ascending) = (place.ends_with("/check-runs"), place.ends_with("/comments"));
    let held = objects.history(place);
    let known = held.iter().copied().take(held.len() - usize::from(lag.is_some()));
    let known = if is_ascending { known.collect_vec() } else { known.rev().collect_vec() };
    let is_asked = |row: &&Value| {
        call.query.iter().all(|(field, value)| match field.as_str() {
            "filter" | "page" | "per_page" => true,
            "check_name" => row["name"] == *value,
            field => row[field] == *value,
        })
    };
    let is_latest_of_name = is_check && call.parameter("filter") != Some("all");
    let rows = known.into_iter().filter(is_asked).unique_by(|row| if is_latest_of_name { row["name"].to_string() } else { row.to_string() }).collect_vec();

    let [page, size] = call.pagination(30);
    let shown = rows.iter().skip((page - 1) * size).take(size).collect_vec();
    let mut listing = found(&if is_check { json!({ "total_count": rows.len(), "check_runs": shown }) } else { json!(shown) });
    let query = Serializer::new(String::new()).extend_pairs(call.query.iter().filter(|(field, _)| field != "page")).append_pair("page", &(page + 1).to_string()).finish();
    let next = (page * size < rows.len()).then(|| HeaderValue::from_str(&format!("<{API}/{place}?{query}>; rel=\"next\"")));
    listing.headers_mut().extend(next.into_iter().flatten().map(|next| (LINK, next)));
    listing
}
