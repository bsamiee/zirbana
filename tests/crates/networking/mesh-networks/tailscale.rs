use core::time::Duration;
use std::{sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use reqwest::header::{ETAG, HeaderValue};
use reqwest::{Method, StatusCode};
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{ProviderError, http};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, online, reply};
use zirbana_machine::Machine;
use zirbana_mesh_networks::tailscale::{Client, Credential, Tailnet};
use zirbana_mesh_networks::{Enrollment, Mesh};

use crate::membership::{ADDRESS, Client as MachineClient, Site, join, on_host};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const POLICY: &str = r#"{
	// Everybody reaches everything until somebody removes this rule
	"ACLs": [{"action": "accept", "src": ["*"], "dst": ["*:*"]}],
	"tagOwners": {"tag:shop": ["autogroup:admin"]},
	"grants": [
		{"src": ["group:ops"], "dst": ["tag:shop"], "ip": ["tcp:22"]}, // for the night shift
	],
}
"#;

#[derive(Debug, Default)]
pub(crate) struct State {
    pub(crate) keys: Vec<Value>,
    pub(crate) devices: Vec<Value>,
    pub(crate) client: Option<MachineClient>,
    pub(crate) policy: String,
    pub(crate) revision: usize,
    pub(crate) edit_after_read: Option<String>,
    pub(crate) is_external: bool,
    pub(crate) findings: Option<Value>,
    pub(crate) commands: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ControlPlane {
    pub(crate) state: Arc<Mutex<State>>,
    pub(crate) devices: Vec<Value>,
    pub(crate) is_near: bool,
}

pub(crate) fn device(id: &str, address: &str) -> Value {
    json!({ "nodeId": id, "hostname": "web", "addresses": [address], "connectedToControl": true, "authorized": true, "tags": ["tag:shop"], "enabledRoutes": ["0.0.0.0/0"], "advertisedRoutes": [] })
}

pub(crate) fn tailnet() -> Result<Tailnet, ProviderError> { Ok(Client::connect(Credential::AccessToken("token"))?.tailnet("shop").tagged(["tag:shop".to_owned()].into())) }

#[async_trait]
impl Cloud for ControlPlane {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let mut state = self.state.lock();
        let body = http::parse::<Value>(request.body()).unwrap_or_default();
        let path = request.uri().path().trim_start_matches("/api/v2/").to_owned();
        let is_named = |record: &Value, field: &str| record.get(field).and_then(Value::as_str).is_some_and(|id| path.split('/').any(|segment| segment == id));
        let response = match (request.method().as_str(), path.as_str()) {
            ("GET", "tailnet/shop/keys") => json!({ "keys": state.keys }),
            ("GET", path) if path.starts_with("tailnet/shop/keys/") => state.keys.iter().find(|key| is_named(key, "id")).cloned().unwrap_or_default(),
            ("POST", "tailnet/shop/keys") => {
                let id = format!("k{}", state.revision);
                state.revision += 1;
                state.keys.push(json!({ "id": id, "keyType": "auth", "description": body.get("description"), "invalid": false }));
                json!({ "id": id, "expires": "2027-01-01T00:00:00Z", "key": "tskey-auth-secret" })
            }
            ("DELETE", path) if path.starts_with("tailnet/shop/keys/") => {
                state.keys.retain(|key| !is_named(key, "id"));
                json!({})
            }
            ("GET", "tailnet/shop/devices") => json!({ "devices": state.devices }),
            ("GET", path) if path.starts_with("device/") => match state.devices.iter().find(|device| is_named(device, "nodeId")) {
                Some(device) => device.clone(),
                None => return reply(StatusCode::NOT_FOUND, "{}"),
            },
            ("POST", path) if path.ends_with("/name") => {
                let name = body.get("name").cloned().unwrap_or_default();
                state.devices.iter_mut().filter(|device| is_named(device, "nodeId")).for_each(|device| device["name"] = name.clone());
                json!({})
            }
            ("POST", path) if path.ends_with("/routes") => {
                let routes = body.get("routes").cloned().unwrap_or_default();
                state.devices.iter_mut().filter(|device| is_named(device, "nodeId")).for_each(|device| device["enabledRoutes"] = routes.clone());
                json!({})
            }
            ("DELETE", path) if path.starts_with("device/") => {
                state.devices.retain(|device| !is_named(device, "nodeId"));
                json!({})
            }
            ("GET", "tailnet/shop/settings") => json!({ "aclsExternallyManagedOn": state.is_external, "aclsExternalLink": "https://git.example.com/policy" }),
            ("GET", "tailnet/shop/acl") => {
                let mut answer = reply(StatusCode::OK, state.policy.clone());
                answer.headers_mut().insert(ETAG, HeaderValue::from(state.revision));
                if let Some(edited) = state.edit_after_read.take() {
                    state.policy = edited;
                    state.revision += 1;
                }
                return answer;
            }
            ("POST", "tailnet/shop/acl/validate") => state.findings.clone().unwrap_or_else(|| json!({})),
            ("POST", "tailnet/shop/acl") => {
                let is_current = request.headers().get("if-match") == Some(&HeaderValue::from(state.revision));
                if !is_current {
                    return reply(StatusCode::PRECONDITION_FAILED, "{}");
                }
                state.policy = String::from_utf8_lossy(request.body()).into_owned();
                state.revision += 1;
                return reply(StatusCode::OK, "");
            }
            _ => return reply(StatusCode::NOT_FOUND, "{}"),
        };
        reply(StatusCode::OK, response.to_string())
    }

    async fn reset(&self) -> Outcome {
        *self.state.lock() = State { devices: self.devices.clone(), policy: POLICY.to_owned(), ..State::default() };
        Ok(())
    }

    fn is_near(&self) -> bool { self.is_near }

    fn writes(&self, request: &Request<Bytes>) -> bool { request.method() != Method::GET && !request.uri().path().ends_with("/validate") }
}

impl Site for ControlPlane {
    const INTERFACE: &'static str = "tailscale0";

    const CLIENT: &'static str = "tailscale";

    fn network(&self) -> Result<Mesh, ProviderError> { Ok(tailnet()?.into()) }

    fn execute(&self, command: &str) -> Option<(u32, Vec<u8>)> {
        let mut state = self.state.lock();
        state.commands.push(command.to_owned());
        let client = state.client.clone();
        let account = |MachineClient { id, login, network }: MachineClient| json!({ "ID": "4323", "Name": login, "NodeID": id, "NetworkProfile": { "DomainName": network } });
        let answer = if command.contains("tailscale status") {
            json!({ "BackendState": if client.is_some() { "Running" } else { "NeedsLogin" } })
        } else if command.contains("localapi GET /localapi/v0/profiles/current") {
            client.map_or_else(|| json!({ "ID": "", "Name": "", "NodeID": "", "NetworkProfile": { "DomainName": "" } }), account)
        } else if command.contains("localapi GET /localapi/v0/profiles/") {
            client.map(account).into_iter().collect()
        } else if command.contains("localapi DELETE /localapi/v0/profiles/4323") {
            state.client = None;
            return Some((0, Vec::new()));
        } else if command.contains("tailscale login") {
            if client.is_some_and(|MachineClient { login, .. }| command.contains(&login)) {
                return Some((1, b"500 Internal Server Error: profile name already in use".to_vec()));
            }
            let Some(key) = state.keys.iter_mut().find(|key| key.get("invalid") == Some(&json!(false))) else { return Some((1, b"invalid key".to_vec())) };
            key["invalid"] = json!(true);
            let login = command.split("--nickname=").nth(1).and_then(|rest| rest.get(..36)).unwrap_or_default().to_owned();
            let hostname = command.split("--hostname=").nth(1).and_then(|rest| rest.split([' ', '\'']).next()).unwrap_or_default();
            let mut joined = device("n1", ADDRESS);
            if let Some(held) = joined.as_object_mut() {
                held.extend([("hostname".to_owned(), hostname.into()), ("name".to_owned(), format!("{hostname}.example.ts.net").into())]);
            }
            state.devices.push(joined);
            state.client = Some(MachineClient { id: "n1".to_owned(), login, network: "shop".to_owned() });
            return Some((0, Vec::new()));
        } else {
            return None;
        };
        Some((0, answer.to_string().into_bytes()))
    }

    fn members(&self) -> Vec<String> { self.state.lock().devices.iter().filter_map(|device| device.get("nodeId")?.as_str().map(str::to_owned)).collect() }

    fn usable_keys(&self) -> usize { self.state.lock().keys.iter().filter(|key| key.get("invalid") == Some(&json!(false))).count() }

    fn occupy(&self, network: &str) {
        let mut state = self.state.lock();
        state.devices.extend((network == "shop").then(|| device("n7", ADDRESS)));
        state.client = Some(MachineClient { id: "n7".to_owned(), login: "somebody@example.com".to_owned(), network: network.to_owned() });
    }

    fn evict(&self) { self.state.lock().devices.clear(); }

    fn commands(&self) -> Vec<String> { self.state.lock().commands.clone() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::free(None, "web")]
#[case::taken_by_another_device(Some("web.example.ts.net"), "web-00000000000000000000000000000007.example.ts.net")]
fn a_device_gets_the_name_of_its_machine_where_nobody_else_has_it(#[case] other: Option<&str>, #[case] want: &str) -> Outcome {
    let others = other.map(|name| {
        let mut other = device("n7", "100.64.0.7");
        other["name"] = name.into();
        other
    });
    let site = ControlPlane { devices: others.into_iter().collect(), ..ControlPlane::default() };
    online(site.clone(), async |_| {
        let test = async |machine: Machine| {
            join(&site.network()?, &machine, &Enrollment { request: Uuid::from_u128(7), name: "web", within: Duration::from_secs(5) }).await?;
            let named = site.state.lock().devices.iter().find(|device| device.get("nodeId") == Some(&json!("n1"))).and_then(|device| device.get("name")?.as_str().map(str::to_owned));
            assert_eq!(named.as_deref(), Some(want));
            Ok(())
        };
        on_host(&site, test).await
    })
}
