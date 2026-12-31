use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use zirbana_accounts::{Provider, ProviderError, http};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, reply};
use zirbana_mesh_networks::Mesh;
use zirbana_mesh_networks::netbird::Client;

use crate::membership::{ADDRESS, Client as MachineClient, Site};

// --- [FIXTURES] ------------------------------------------------------------------------

const MANAGEMENT_API: &str = "https://mesh.example.com/api";

#[derive(Debug, Default)]
pub(crate) struct State {
    pub(crate) objects: BTreeMap<String, Value>,
    pub(crate) client: Option<MachineClient>,
    pub(crate) commands: Vec<String>,
    pub(crate) created: usize,
    pub(crate) assigned_after_listing: Option<(String, Value)>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ManagementApi {
    pub(crate) state: Arc<Mutex<State>>,
    pub(crate) is_near: bool,
}

pub(crate) fn client() -> Result<Client, Box<dyn core::error::Error>> { Ok(Client::connect(Url::parse(MANAGEMENT_API)?, "token")?) }

pub(crate) fn api() -> Result<http::Client, ProviderError> { http::Client::hosted(Provider::Netbird, MANAGEMENT_API) }

pub(crate) fn peer(name: &str, address: &str, groups: &Value) -> Value {
    json!({ "name": name, "dns_label": format!("{name}.netbird.cloud"), "ip": address, "connected": true, "approval_required": false, "ssh_enabled": true,
        "login_expiration_enabled": false, "inactivity_expiration_enabled": true, "groups": groups })
}

impl State {
    fn list(&self, collection: &str) -> Vec<Value> {
        let members = self.objects.iter().filter(|(path, _)| path.rsplit_once('/').is_some_and(|(parent, _)| parent == collection));
        members.map(|(path, object)| self.response(path, object)).collect()
    }

    fn response(&self, path: &str, object: &Value) -> Value {
        let mut segments = path.rsplit('/');
        let id = segments.next().unwrap_or_default();
        let peers = || self.objects.iter().filter(|(path, _)| path.starts_with("peers/"));
        let is_member = |peer: &Value| peer.get("groups").and_then(Value::as_array).into_iter().flatten().any(|group| group.get("id").and_then(Value::as_str) == Some(id));
        let joined = match segments.next() {
            Some("resources") => {
                let groups = object.get("groups").and_then(Value::as_array).into_iter().flatten();
                vec![("groups", groups.map(|group| json!({ "id": group })).collect())]
            }
            Some("networks") => ["routers", "resources"].map(|kind| (kind, self.list(&format!("{path}/{kind}")).iter().filter_map(|record| record.get("id").cloned()).collect())).into(),
            Some("groups") => vec![("peers", peers().filter(|(_, peer)| is_member(peer)).map(|(path, _)| json!({ "id": path.trim_start_matches("peers/") })).collect())],
            Some("setup-keys") => vec![("key", "nb-setup-secret".into())],
            _ => Vec::new(),
        };
        let fields = object.as_object().into_iter().flatten().map(|(field, value)| (field.as_str(), value.clone()));
        fields.chain([("id", id.into())]).chain(joined).collect()
    }

    fn disconnect(&mut self, path: &str, login: &str) {
        let joined = self.client.iter_mut().filter(|client| path == "peers/p1" && client.id == "web");
        joined.for_each(|client| login.clone_into(&mut client.login));
    }

    fn is_assigned(&self, group: &str) -> bool {
        let keys = self.objects.iter().filter(|(path, _)| path.starts_with("setup-keys/"));
        keys.filter_map(|(_, key)| key.get("auto_groups")?.as_array()).flatten().any(|assigned| assigned.as_str() == Some(group))
    }

    fn is_routed(&self, peer: &str) -> bool { self.objects.iter().any(|(path, object)| path.contains("/routers/") && object.get("peer").and_then(Value::as_str) == Some(peer)) }
}

#[async_trait]
impl Cloud for ManagementApi {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let mut state = self.state.lock();
        let path = request.uri().path().trim_start_matches("/api/");
        let body = http::parse::<Value>(request.body()).unwrap_or_default();
        let response = match (request.method().as_str(), path) {
            ("GET", "networks/routers" | "networks/resources") => {
                let within = format!("{}/", path.trim_start_matches("networks"));
                state.objects.iter().filter(|(path, _)| path.contains(&within)).map(|(path, record)| state.response(path, record)).collect()
            }
            ("GET", "groups") => {
                let listed = state.list("groups").into();
                if let Some((peer, group)) = state.assigned_after_listing.take() {
                    state.objects.get_mut(&peer).and_then(|peer| peer.get_mut("groups")?.as_array_mut()).into_iter().for_each(|groups| groups.push(group.clone()));
                }
                listed
            }
            ("GET", "exit-nodes" | "reverse-proxies/services") => return reply(StatusCode::NOT_FOUND, "{}"),
            ("GET", path) => match state.objects.get(path) {
                Some(object) => state.response(path, object),
                None if path.starts_with("peers/") => return reply(StatusCode::NOT_FOUND, "{}"),
                None => state.list(path).into(),
            },
            ("POST", collection) if collection.ends_with("/resources") && state.objects.values().any(|record| record.get("name") == body.get("name")) =>
                return reply(StatusCode::UNPROCESSABLE_ENTITY, "{}"),
            ("POST", collection) => {
                state.created += 1;
                let created = format!("{collection}/made-{}", state.created);
                state.objects.insert(created.clone(), body.clone());
                state.response(&created, &body)
            }
            ("PUT", path) if path.starts_with("peers/") => {
                let Some(peer) = state.objects.get_mut(path) else { return reply(StatusCode::NOT_FOUND, "{}") };
                let retained = ["name", "ssh_enabled", "login_expiration_enabled", "inactivity_expiration_enabled"];
                if retained.iter().any(|field| peer.get(field) != body.get(field)) {
                    return reply(StatusCode::UNPROCESSABLE_ENTITY, "{}");
                }
                peer["approval_required"] = body.get("approval_required").cloned().unwrap_or_default();
                peer.clone()
            }
            ("PUT", path) if path.starts_with("groups/") => {
                let group = json!({ "id": path.trim_start_matches("groups/"), "name": body.get("name") });
                let members = body.get("peers").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(|id| format!("peers/{id}")).collect::<BTreeSet<_>>();
                if !members.iter().all(|member| state.objects.contains_key(member)) {
                    return reply(StatusCode::NOT_FOUND, "{}");
                }
                for (path, peer) in state.objects.iter_mut().filter(|(path, _)| path.starts_with("peers/")) {
                    let Some(groups) = peer.get_mut("groups").and_then(Value::as_array_mut) else { continue };
                    groups.retain(|assigned| assigned.get("id") != group.get("id"));
                    groups.extend(members.contains(path).then(|| group.clone()));
                }
                group
            }
            ("PUT", path) if path.starts_with("routes/") && body.get("domains").is_some() => return reply(StatusCode::UNPROCESSABLE_ENTITY, "{}"),
            ("PUT", path) => {
                state.objects.insert(path.to_owned(), body.clone());
                body
            }
            ("DELETE", path) if path.strip_prefix("peers/").is_some_and(|peer| state.is_routed(peer)) => return reply(StatusCode::PRECONDITION_FAILED, "{}"),
            ("DELETE", path) if path.strip_prefix("groups/").is_some_and(|group| state.is_assigned(group)) => return reply(StatusCode::BAD_REQUEST, "{}"),
            ("DELETE", path) => {
                state.disconnect(path, "disconnected");
                let inside = format!("{path}/");
                state.objects.retain(|record, _| record != path && !record.starts_with(&inside));
                json!({})
            }
            _ => return reply(StatusCode::NOT_FOUND, "{}"),
        };
        reply(StatusCode::OK, response.to_string())
    }

    async fn reset(&self) -> Outcome {
        let servers = json!([{ "id": "servers", "name": "servers" }]);
        let route = |network: &str, domains: &[&str]| {
            json!({
                "network_id": "exit", "network": network, "peer": "n1", "enabled": true, "description": "", "domains": domains,
                "metric": 9999, "masquerade": true, "keep_route": false, "groups": ["all"]
            })
        };
        let resource = json!({ "name": "printers", "description": "", "type": "subnet", "address": "10.9.0.0/16", "enabled": false, "groups": ["office"] });
        let everybody = json!([{ "id": "servers" }]);
        let rule = json!({ "name": "Default", "enabled": true, "action": "accept", "bidirectional": true, "protocol": "all", "sources": everybody, "destinations": everybody });
        let objects = BTreeMap::from([
            ("groups/servers".to_owned(), json!({ "name": "servers" })),
            ("peers/n1".to_owned(), peer("router", "10.64.0.1", &servers)),
            ("policies/default".to_owned(), json!({ "name": "Default", "enabled": true, "rules": [rule] })),
            ("routes/exit".to_owned(), route("0.0.0.0/0", &[])),
            ("routes/names".to_owned(), route("192.0.2.0/32", &["example.com"])),
            ("networks/office".to_owned(), json!({ "name": "office" })),
            ("networks/office/resources/printers".to_owned(), resource),
            ("networks/office/routers/n1".to_owned(), json!({ "peer": "", "peer_groups": ["servers"], "metric": 1, "masquerade": true, "enabled": true })),
        ]);
        *self.state.lock() = State { objects, ..State::default() };
        Ok(())
    }

    fn is_near(&self) -> bool { self.is_near }
}

pub(crate) fn network_in(groups: &[&str]) -> Result<Mesh, ProviderError> {
    let endpoint = Url::parse(MANAGEMENT_API).map_err(ProviderError::sdk(Provider::Netbird, "address the API"))?;
    Ok(Client::connect(endpoint, "token")?.in_groups(groups.iter().map(|&group| group.to_owned()).collect()).into())
}

impl Site for ManagementApi {
    const INTERFACE: &'static str = "wt0";

    const CLIENT: &'static str = "netbird";

    fn network(&self) -> Result<Mesh, ProviderError> { network_in(&["servers"]) }

    fn execute(&self, command: &str) -> Option<(u32, Vec<u8>)> {
        let mut state = self.state.lock();
        state.commands.push(command.to_owned());
        if command.contains("netbird status") {
            let answer = match &state.client {
                None => json!({ "daemonStatus": "SessionExpired", "management": { "url": "https://api.netbird.io:443" }, "netbirdIp": "", "fqdn": "" }),
                Some(MachineClient { network, login, .. }) if login == "down" => json!({ "daemonStatus": "Idle", "management": { "url": network }, "netbirdIp": "", "fqdn": "" }),
                Some(MachineClient { id, network, .. }) =>
                    json!({ "daemonStatus": "Connected", "management": { "url": network }, "netbirdIp": format!("{ADDRESS}/16"), "fqdn": format!("{id}.netbird.cloud") }),
            };
            state.client.take_if(|client| client.login == "disconnected");
            state.client.iter_mut().filter(|client| client.login == "deleted").for_each(|client| "disconnected".clone_into(&mut client.login));
            return Some((0, answer.to_string().into_bytes()));
        }
        command.contains("netbird up").then(|| {
            let mut keys = state.objects.iter_mut().filter(|(path, key)| path.starts_with("setup-keys/") && key.get("used").is_none());
            let Some((_, key)) = keys.next() else { return (1, b"invalid setup key".to_vec()) };
            key["used"] = json!(true);
            let key = key.clone();
            let groups = key.get("auto_groups").and_then(Value::as_array).into_iter().flatten().filter_map(|id| {
                let group = state.objects.get(&format!("groups/{}", id.as_str()?))?;
                Some(json!({ "id": id, "name": group.get("name") }))
            });
            let groups = groups.collect::<Value>();
            state.objects.insert("peers/p1".to_owned(), peer("web", ADDRESS, &groups));
            state.client = Some(MachineClient { id: "web".to_owned(), login: String::new(), network: "https://mesh.example.com:443".to_owned() });
            (0, Vec::new())
        })
    }

    fn members(&self) -> Vec<String> { self.state.lock().objects.keys().filter_map(|path| path.strip_prefix("peers/")).filter(|id| *id != "n1").map(str::to_owned).collect() }

    fn usable_keys(&self) -> usize { self.state.lock().objects.iter().filter(|(path, key)| path.starts_with("setup-keys/") && key.get("used").is_none()).count() }

    fn occupy(&self, network: &str) {
        let mut state = self.state.lock();
        if network == "shop" {
            state.objects.insert("peers/n7".to_owned(), peer("desk", ADDRESS, &json!([])));
        }
        let host = if network == "shop" { "mesh" } else { network };
        state.client = Some(MachineClient { id: "desk".to_owned(), login: String::new(), network: format!("https://{host}.example.com:443") });
    }

    fn evict(&self) {
        let mut state = self.state.lock();
        state.objects.remove("peers/p1");
        state.disconnect("peers/p1", "deleted");
    }

    fn commands(&self) -> Vec<String> { self.state.lock().commands.clone() }
}
