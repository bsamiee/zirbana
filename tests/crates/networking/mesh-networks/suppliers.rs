#![cfg_attr(target_os = "linux", feature(nonpoison_mutex, sync_nonpoison))]
#![cfg(target_os = "linux")]

use core::assert_matches;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use async_trait::async_trait;
use futures::TryStreamExt;
use ipnet::IpNet;
use reqwest::{Method, StatusCode, Url};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, ObjectReference, Provider, ProviderError, Supplier, http};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Internet, Loss, Outcome, Reply, Request, converges, online, reply, swept};
use zirbana_faults::Fault;
use zirbana_mesh_networks::peers::{Change, EnrollmentKeySpec, Peer, Peers};
use zirbana_mesh_networks::{netbird, tailscale};

// --- [FIXTURES] ------------------------------------------------------------------------

const MANAGEMENT_API: &str = "https://mesh.example.com/api";
const OAUTH_CLIENT: tailscale::Credential<'static> = tailscale::Credential::OauthClient { id: "id", secret: "secret" };

fn answer(request: &Request<Bytes>) -> Option<Value> {
    let peer = json!({ "id": "chacbco6lnnbn6cg5s90", "name": "stage-host-1", "ip": "10.64.0.1", "connected": true, "approval_required": false, "disapproval_reason": "", "groups": null });
    let name = format!("web-{}", Uuid::nil().simple());
    let key = |id: &str| json!({ "id": id, "name": name, "description": name, "keyType": "auth", "expires": "2027-01-01T00:00:00Z", "valid": true });
    let routes = json!(["10.0.0.0/16"]);
    let device = json!({ "id": "92960230385", "nodeId": "n292kg92CNTRL", "hostname": "pangolin", "addresses": ["100.87.74.78"], "connectedToControl": true, "enabledRoutes": routes,
        "advertisedRoutes": routes });
    match request.uri().path() {
        "/api/peers" => Some(json!([peer])),
        "/api/peers/chacbco6lnnbn6cg5s90" => Some(peer),
        "/api/networks" if request.method() == "GET" => Some(json!([])),
        "/api/networks" => Some(json!({ "id": "chacdk86lnnboviihd7g" })),
        "/api/networks/routers" | "/api/routes" => Some(json!([])),
        "/api/networks/chacdk86lnnboviihd7g/routers" | "/api/networks/chacdk86lnnboviihd7g/resources" | "/api/v2/device/n292kg92CNTRL/routes" => Some(json!({})),
        "/api/v2/oauth/token" => Some(json!({ "access_token": "tskey-client", "expires_in": 3600 })),
        "/api/v2/tailnet/shop/devices" => Some(json!({ "devices": [device] })),
        "/api/v2/device/n292kg92CNTRL" => Some(device),
        "/api/setup-keys" if request.method() == "GET" => Some(json!([key("k1"), key("k2")])),
        "/api/v2/tailnet/shop/keys" if request.method() == "GET" => Some(json!({ "keys": [{"id":"k1"}, {"id":"k2"}, {"id":"k3"}] })),
        "/api/v2/tailnet/shop/keys/k1" => Some(key("k1")),
        "/api/v2/tailnet/shop/keys/k2" => Some(key("k2")),
        "/api/v2/tailnet/shop/keys/k3" => Some(json!({ "id":"k3", "keyType": "client" })),
        "/api/setup-keys" | "/api/v2/tailnet/shop/keys" => Some(json!({ "id": "k123456CNTRL", "expires": "2027-01-01T00:00:00Z", "key": "tskey-auth" })),
        _ => None,
    }
}

async fn interrupt_requests(internet: &Internet, peers: &dyn Peers, id: &str) -> Outcome {
    let supplier: &dyn Supplier<Peer> = peers;
    let observation = supplier.read(Lookup::Id(id)).await?.ok_or("the control plane lost its peer")?;
    let record = supplier.record(&observation, Some(Uuid::new_v4())).await?;
    let groups = BTreeSet::from(["tag:server".to_owned()]);
    let change = Change::Routes(BTreeMap::from([("10.1.0.0/16".parse()?, true)]));
    let key = EnrollmentKeySpec { request: Uuid::new_v4(), description: "web", groups: &groups, lifetime: Duration::from_hours(24), ephemeral: false };
    for (fault, loss) in Loss::EVERY {
        swept(fault, async |line| {
            let reads = async { (supplier.read(Lookup::Id(id)).await, supplier.discover().try_collect::<Vec<_>>().await) };
            let (read, peers_list) = internet.losing(line, loss, reads).await;
            assert!(!matches!(read, Ok(None)) && peers_list.as_ref().map_or(true, |peers_list| peers_list.len() == 1), "{line} {loss}: a failed read shows {read:?} and {peers_list:?}");
            Ok(())
        })
        .await?;
        swept(fault, async |line| {
            internet.written();
            let work = async {
                [
                    (supplier.remove(&record, Uuid::new_v4()).await.map(drop), internet.written()),
                    (supplier.change(&record, &change, Uuid::new_v4()).await.map(drop), internet.written()),
                    (peers.create_enrollment_key(&key).await.map(drop), internet.written()),
                    (peers.delete_enrollment_keys(Uuid::nil()).await.map(drop), internet.written()),
                ]
            };
            let answers = internet.losing_writes(line, loss, work).await;
            let rejected_write = answers.iter().any(|(answer, written)| *written > 0 && answer.as_ref().is_err_and(ProviderError::is_rejected));
            assert!(!rejected_write, "{line} {loss}: a write that reached the control plane counts as refused: {answers:?}");
            Ok(())
        })
        .await?;
    }
    internet.written();
    let elsewhere = peers.delete_enrollment_keys(Uuid::new_v4()).await?;
    assert_eq!((elsewhere, internet.written()), (Vec::new(), 0), "a request that issued no key deletes none");
    Ok(())
}

async fn set_routes(supplier: &dyn Supplier<Peer>, record: &ObjectReference, ranges: &[&str], enabled: bool) -> Outcome {
    let change = ranges.iter().map(|range| range.parse::<IpNet>().map(|prefix| (prefix, enabled))).collect::<Result<BTreeMap<_, _>, _>>()?;
    supplier.change(record, &Change::Routes(change), Uuid::new_v4()).await?;
    Ok(())
}

async fn preserves_unrelated_routes(internet: &Internet, supplier: &dyn Supplier<Peer>) -> Outcome<ObjectReference> {
    let observation = supplier.read(Lookup::Id("n1")).await?.ok_or("the control plane lost its peer")?;
    assert_eq!((observation.ready, observation.observed.connected), (false, Some(true)), "a peer that nobody approved is connected and not ready");
    let record = supplier.record(&observation, Some(Uuid::new_v4())).await?;
    let ranges = ["10.0.3.7/16", "10.1.0.0/16"];
    let all = ["0.0.0.0/0", "10.0.0.0/16", "10.1.0.0/16"];
    let enabled = async |(): &()| -> Outcome<Vec<String>> {
        let routes = supplier.require(&record).await?.observed.routes.ok_or("the peer lost its routes")?;
        Ok(routes.enabled.iter().map(ToString::to_string).collect())
    };
    let advertise = async || set_routes(supplier, &record, &ranges, true).await;
    converges(internet, async || Ok(()), async |()| advertise().await, &enabled).await?;
    assert_eq!(enabled(&()).await?, all, "the exit route somebody else enabled stays");
    converges(internet, &advertise, async |()| set_routes(supplier, &record, &ranges, false).await, &enabled).await?;
    assert_eq!(enabled(&()).await?, ["0.0.0.0/0"], "the withdrawn ranges alone go");
    advertise().await?;
    assert_eq!(enabled(&()).await?, all, "a withdrawn range is enabled again");
    Ok(record)
}

#[derive(Debug, Default)]
struct Tailnet {
    keys: Mutex<Vec<Value>>,
    grants: AtomicUsize,
    routes: Mutex<Value>,
}

#[async_trait]
impl Cloud for Tailnet {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let body = http::parse::<Value>(request.body()).unwrap_or_default();
        let expired = self.grants.load(Ordering::Relaxed) < 2 && request.headers().get("authorization").is_some_and(|header| header == "Bearer grant-1");
        let response = match (request.method().as_str(), request.uri().path().trim_start_matches("/api/v2/")) {
            ("POST", "oauth/token") => {
                let grants = self.grants.fetch_add(1, Ordering::Relaxed) + 1;
                json!({ "access_token": format!("grant-{grants}"), "expires_in": 3600 })
            }
            _ if expired => return reply(StatusCode::UNAUTHORIZED, "{}"),
            ("GET", "tailnet/shop/keys") => json!({ "keys": self.keys.lock().iter().map(|key| json!({"id": key.get("id")})).collect::<Vec<_>>() }),
            ("GET", path) if let Some(id) = path.strip_prefix("tailnet/shop/keys/") => {
                let keys = self.keys.lock();
                let Some(key) = keys.iter().find(|key| key.get("id").and_then(Value::as_str) == Some(id)) else { return reply(StatusCode::NOT_FOUND, "{}") };
                key.clone()
            }
            ("POST", "tailnet/shop/keys") => {
                let id = format!("k{}", Uuid::new_v4().simple());
                self.keys.lock().push(json!({ "keyType": "auth", "id": id, "description": body.get("description"), "expires": "2027-01-01T00:00:00Z" }));
                json!({ "id": id, "expires": "2027-01-01T00:00:00Z", "key": "tskey-auth" })
            }
            ("DELETE", path) => {
                self.keys.lock().retain(|key| !path.ends_with(key.get("id").and_then(Value::as_str).unwrap_or_default()));
                json!({})
            }
            ("POST", "device/n1/routes") => {
                *self.routes.lock() = body.get("routes").cloned().unwrap_or_default();
                json!({})
            }
            ("GET", "device/n1") => {
                let enabled = self.routes.lock();
                json!({ "nodeId": "n1", "hostname": "web", "addresses": [], "connectedToControl": true, "authorized": false, "enabledRoutes": *enabled, "advertisedRoutes": *enabled })
            }
            _ => return reply(StatusCode::NOT_FOUND, "{}"),
        };
        reply(StatusCode::OK, response.to_string())
    }

    async fn reset(&self) -> Outcome {
        self.keys.lock().clear();
        self.grants.store(0, Ordering::Relaxed);
        *self.routes.lock() = json!(["0.0.0.0/0"]);
        Ok(())
    }
}

#[derive(Debug, Default)]
struct ManagementApi(Mutex<BTreeMap<String, Value>>);

impl ManagementApi {
    fn list(objects: &BTreeMap<String, Value>, collection: &str) -> Vec<Value> {
        let members = objects.iter().filter(|(path, _)| path.rsplit_once('/').is_some_and(|(parent, _)| parent == collection));
        members.map(|(path, object)| Self::response(objects, path, object)).collect()
    }

    fn response(objects: &BTreeMap<String, Value>, path: &str, object: &Value) -> Value {
        let mut segments = path.rsplit('/');
        let id = ("id", segments.next().into());
        let joined = match segments.next() {
            Some("resources") => {
                let groups = object.get("groups").and_then(Value::as_array).into_iter().flatten();
                Some(("groups", groups.map(|group| json!({ "id": group })).collect()))
            }
            Some("networks") => Some(("routers", Self::list(objects, &format!("{path}/routers")).iter().filter_map(|router| router.get("id").cloned()).collect())),
            _ => None,
        };
        let fields = object.as_object().into_iter().flatten().map(|(field, value)| (field.as_str(), value.clone()));
        fields.chain([id]).chain(joined).collect()
    }
}

#[async_trait]
impl Cloud for ManagementApi {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let mut objects = self.0.lock();
        let path = request.uri().path().trim_start_matches("/api/");
        let body = http::parse::<Value>(request.body()).unwrap_or_default();
        let is_routed = |id: &str| objects.iter().any(|(record, object)| record.contains("/routers/") && object.get("peer").and_then(Value::as_str) == Some(id));
        let response = match (request.method().as_str(), path) {
            ("GET", "networks/routers") => {
                let routers = objects.iter().filter(|(record, _)| record.contains("/routers/"));
                routers.map(|(record, router)| Self::response(&objects, record, router)).collect()
            }
            ("GET", path) => match objects.get(path) {
                Some(object) => Self::response(&objects, path, object),
                None if path.starts_with("peers/") => return reply(StatusCode::NOT_FOUND, "{}"),
                None => Self::list(&objects, path).into(),
            },
            ("POST", collection) if collection.ends_with("/resources") && objects.values().any(|record| record.get("name") == body.get("name")) =>
                return reply(StatusCode::UNPROCESSABLE_ENTITY, "{}"),
            ("POST", collection) => {
                let created = format!("{collection}/made-{}", objects.len());
                let shown = Self::response(&objects, &created, &body);
                objects.insert(created, body);
                shown
            }
            ("PUT", "peers/n1") => {
                let Some(peer) = objects.get_mut(path) else { return reply(StatusCode::NOT_FOUND, "{}") };
                let retained = ["name", "ssh_enabled", "login_expiration_enabled", "inactivity_expiration_enabled"];
                if retained.iter().any(|field| peer.get(field) != body.get(field)) {
                    return reply(StatusCode::UNPROCESSABLE_ENTITY, "{}");
                }
                let Some(approval) = body.get("approval_required") else { return reply(StatusCode::BAD_REQUEST, "{}") };
                peer["approval_required"] = approval.clone();
                peer.clone()
            }
            ("PUT", path) if path.starts_with("routes/") && body.get("domains").is_some() => return reply(StatusCode::UNPROCESSABLE_ENTITY, "{}"),
            ("PUT", path) => {
                objects.insert(path.to_owned(), body.clone());
                body
            }
            ("DELETE", path) if path.strip_prefix("peers/").is_some_and(is_routed) => return reply(StatusCode::PRECONDITION_FAILED, "{}"),
            ("DELETE", path) => {
                let inside = format!("{path}/");
                objects.retain(|record, _| record != path && !record.starts_with(&inside));
                json!({})
            }
            _ => return reply(StatusCode::NOT_FOUND, "{}"),
        };
        reply(StatusCode::OK, response.to_string())
    }

    async fn reset(&self) -> Outcome {
        let peer = json!({ "name": "web", "ip": "10.64.0.1", "connected": true, "approval_required": true,
            "ssh_enabled": true, "login_expiration_enabled": false, "inactivity_expiration_enabled": true, "groups": [{ "id": "servers" }] });
        let route = |network: &str, domains: &[&str]| {
            json!({
                "network_id": "exit", "network": network, "peer": "n1", "enabled": true, "description": "", "domains": domains,
                "metric": 9999, "masquerade": true, "keep_route": false, "groups": ["all"]
            })
        };
        let resource = json!({ "name": "printers", "description": "", "type": "subnet", "address": "10.9.0.0/16", "enabled": false, "groups": ["office"] });
        *self.0.lock() = BTreeMap::from([
            ("peers/n1".to_owned(), peer),
            ("routes/exit".to_owned(), route("0.0.0.0/0", &[])),
            ("routes/names".to_owned(), route("192.0.2.0/32", &["example.com"])),
            ("networks/office".to_owned(), json!({ "name": "office" })),
            ("networks/office/resources/printers".to_owned(), resource),
            ("networks/office/routers/n1".to_owned(), json!({ "peer": "", "peer_groups": ["servers"], "metric": 1, "masquerade": true, "enabled": true })),
        ]);
        Ok(())
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn netbird_distinguishes_failed_reads_and_unconfirmed_writes() -> Outcome {
    online(Answers(answer), async |internet| interrupt_requests(internet, &netbird::Client::connect(Url::parse(MANAGEMENT_API)?, "token")?, "chacbco6lnnbn6cg5s90").await)
}

#[test]
fn netbird_lists_peers_without_the_networks_api() -> Outcome {
    online(Answers(|request| answer(request).filter(|_| !request.uri().path().starts_with("/api/networks"))), async |_| {
        let supplier: &dyn Supplier<Peer> = &netbird::Client::connect(Url::parse(MANAGEMENT_API)?, "token")?;
        let peers_list = supplier.list().map_ok(|observation| (observation.identity.id, observation.observed.routes)).try_collect::<Vec<_>>().await?;
        assert_eq!(peers_list, [("chacbco6lnnbn6cg5s90".to_owned(), None)], "a peer remains visible without the networks API");
        Ok(())
    })
}

#[test]
fn a_network_deleted_during_discovery_leaves_other_netbird_routes_visible() -> Outcome {
    let listed = Answers(|request| match request.uri().path() {
        "/api/networks" => Some(json!([
            { "id": "gone", "name": "gone", "routers": ["missing"] },
            { "id": "leaving", "name": "leaving", "routers": ["old"] },
            { "id": "office", "name": "office", "routers": ["current"] }
        ])),
        "/api/networks/routers" => Some(json!([
            { "id": "old", "peer": "chacbco6lnnbn6cg5s90", "enabled": true },
            { "id": "current", "peer": "chacbco6lnnbn6cg5s90", "enabled": true }
        ])),
        "/api/networks/office/resources" => Some(json!([{ "id": "printers", "name": "printers", "address": "10.9.0.0/16", "enabled": true }])),
        _ => answer(request),
    });
    online(listed, async |_| {
        let supplier: &dyn Supplier<Peer> = &netbird::Client::connect(Url::parse(MANAGEMENT_API)?, "token")?;
        let peer = supplier.read(Lookup::Id("chacbco6lnnbn6cg5s90")).await?.ok_or("missing peer")?;
        let routes = peer.observed.routes.ok_or("the office routes were lost with an unrelated network")?;
        assert_eq!(routes.enabled, BTreeSet::from(["10.9.0.0/16".parse::<IpNet>()?]));
        Ok(())
    })
}

#[test]
fn tailscale_distinguishes_failed_reads_and_unconfirmed_writes() -> Outcome {
    online(Answers(answer), async |internet| interrupt_requests(internet, &tailscale::Client::connect(tailscale::Credential::AccessToken("token"))?.tailnet("shop"), "n292kg92CNTRL").await)
}

#[test]
fn tailscale_reports_a_failed_grant_during_device_lookup() -> Outcome {
    online(Answers(|request| answer(request).filter(|_| request.uri().path() != "/api/v2/oauth/token")), async |_| {
        let supplier: &dyn Supplier<Peer> = &tailscale::Client::connect(OAUTH_CLIENT)?.tailnet("shop");
        assert_matches!(supplier.read(Lookup::Id("n292kg92CNTRL")).await, Err(ProviderError::Unissued(_)), "a failed grant prevents the device lookup");
        Ok(())
    })
}

#[test]
fn tailscale_reads_the_details_of_each_listed_key_that_still_exists() -> Outcome {
    let listing = Answers(|request| match request.uri().path() {
        "/api/v2/tailnet/shop/keys" => Some(json!({ "keys": [{ "id": "old" }, { "id": "client" }, { "id": "gone" }] })),
        "/api/v2/tailnet/shop/keys/old" => Some(json!({ "id": "old", "description": "web", "keyType": "auth", "invalid": true })),
        "/api/v2/tailnet/shop/keys/client" => Some(json!({ "id": "client", "keyType": "client" })),
        _ => None,
    });
    online(listing, async |_| {
        let peers = tailscale::Client::connect(tailscale::Credential::AccessToken("token"))?.tailnet("shop");
        let keys = peers.enrollment_keys().await?;
        let keys = keys.iter().map(|key| (key.name.as_str(), key.usable)).collect::<Vec<_>>();
        assert_eq!(keys, [("web", false)]);
        Ok(())
    })
}

#[test]
fn tailscale_replaces_an_unconfirmed_key_after_grant_expiry() -> Outcome {
    online(Tailnet::default(), async |internet| {
        let groups = BTreeSet::from(["tag:server".to_owned()]);
        swept(Fault::Unanswered, async |line| {
            internet.reset().await?;
            let peers = tailscale::Client::connect(OAUTH_CLIENT)?.tailnet("shop");
            let spec = EnrollmentKeySpec { request: Uuid::new_v4(), description: "web", groups: &groups, lifetime: Duration::from_mins(10), ephemeral: false };
            let first = internet.losing_writes(line, Loss::Closed, peers.create_enrollment_key(&spec)).await;
            let issued = peers.create_enrollment_key(&spec).await?;
            let record = peers.enrollment_keys().await?;
            assert_eq!(record.iter().map(|key| &key.id).collect::<Vec<_>>(), [&issued.id], "{line}: the key nobody received is gone, after {:?}", first.err());
            assert_eq!(peers.delete_enrollment_keys(spec.request).await?, record, "{line} revokes the replacement key");
            Ok(())
        })
        .await
    })
}

#[test]
fn an_invalid_replacement_preserves_the_previous_key() -> Outcome {
    online(Tailnet::default(), async |internet| {
        let peers = tailscale::Client::connect(OAUTH_CLIENT)?.tailnet("shop");
        let groups = BTreeSet::from(["tag:server".to_owned()]);
        let spec = EnrollmentKeySpec { request: Uuid::new_v4(), description: "web", groups: &groups, lifetime: Duration::from_mins(10), ephemeral: false };
        let key = peers.create_enrollment_key(&spec).await?;
        internet.written();
        let replacement = peers.create_enrollment_key(&EnrollmentKeySpec { description: "web/invalid", ..spec }).await;
        assert_matches!(replacement, Err(ProviderError::Refused { .. }), "an invalid request must preserve the usable key");
        assert_eq!(internet.written(), 0, "the provider received no key change");
        assert_eq!(peers.enrollment_keys().await?.into_iter().map(|entry| entry.id).collect::<Vec<_>>(), [key.id], "the old key remains usable");
        Ok(())
    })
}

#[test]
fn conflicting_prefixes_leave_the_peer_unchanged() -> Outcome {
    online(Tailnet::default(), async |internet| {
        let supplier: &dyn Supplier<Peer> = &tailscale::Client::connect(tailscale::Credential::AccessToken("token"))?.tailnet("shop");
        let peer = supplier.read(Lookup::Id("n1")).await?.ok_or("missing peer")?;
        let reference = supplier.record(&peer, Some(Uuid::new_v4())).await?;
        let edits = BTreeMap::from([("10.0.0.0/16".parse()?, false), ("10.0.0.1/16".parse()?, true)]);
        internet.written();
        assert_matches!(supplier.change(&reference, &Change::Routes(edits), Uuid::new_v4()).await, Err(ProviderError::Refused { .. }), "conflicting edits must be refused");
        assert_eq!(internet.written(), 0, "the provider received no route change");
        Ok(())
    })
}

#[test]
fn tailscale_preserves_unrelated_routes() -> Outcome {
    online(Tailnet::default(), async |internet| preserves_unrelated_routes(internet, &tailscale::Client::connect(tailscale::Credential::AccessToken("token"))?.tailnet("shop")).await.map(drop))
}

#[test]
fn approval_changes_preserve_peer_settings_and_resume_without_another_write() -> Outcome {
    online(ManagementApi::default(), async |internet| {
        let peers: &dyn Peers = &netbird::Client::connect(Url::parse(MANAGEMENT_API)?, "token")?;
        let supplier: &dyn Supplier<Peer> = peers;
        let within = Duration::from_mins(1);
        let peer = peers.peer_at("10.64.0.1".parse()?, within).await?;
        let reference = supplier.record(&peer, Some(Uuid::new_v4())).await?;
        for approved in [true, false] {
            let request = Uuid::new_v4();
            let change = Change::Approval(approved);
            internet.written();
            let first = supplier.settle(&reference, &change, request, within).await?;
            let second = supplier.settle(&reference, &change, request, within).await?;
            assert_eq!((first.ready, second.ready, internet.written()), (approved, approved, 1), "only an approved peer can route traffic");
        }
        Ok(())
    })
}

#[test]
fn removing_a_peer_reclaims_all_its_own_route_networks() -> Outcome {
    online(ManagementApi::default(), async |_| {
        let api = http::Client::hosted(Provider::Netbird, MANAGEMENT_API)?;
        let network = json!({ "name": "n1", "description": "Routes for peer n1" });
        for _ in 0..2 {
            let created = api.write::<Value>(Method::POST, ["networks"], &network).await?;
            let id = created.get("id").and_then(Value::as_str).ok_or("missing network")?;
            api.submit(Method::POST, ["networks", id, "routers"], Some(&json!({ "peer": "n1", "enabled": true }))).await?;
        }
        let supplier: &dyn Supplier<Peer> = &netbird::Client::connect(Url::parse(MANAGEMENT_API)?, "token")?;
        let peer = supplier.read(Lookup::Id("n1")).await?.ok_or("peer missing")?;
        let reference = supplier.record(&peer, Some(Uuid::new_v4())).await?;
        supplier.remove(&reference, Uuid::new_v4()).await?;
        let networks = api.get::<Vec<Value>>(["networks"], &[]).await?;
        let names = networks.iter().filter_map(|network| network.get("name")?.as_str()).collect::<Vec<_>>();
        assert_eq!(names, ["office"], "an unrelated network must remain");
        Ok(())
    })
}

#[test]
fn netbird_preserves_unrelated_routes() -> Outcome {
    online(ManagementApi::default(), async |internet| {
        let supplier: &dyn Supplier<Peer> = &netbird::Client::connect(Url::parse(MANAGEMENT_API)?, "token")?;
        let record = preserves_unrelated_routes(internet, supplier).await?;
        internet.written();
        set_routes(supplier, &record, &["0.0.0.0/0"], false).await?;
        set_routes(supplier, &record, &["0.0.0.0/0"], true).await?;
        assert_eq!(internet.written(), 2, "the older route is switched where it stands");
        let office = "10.9.0.0/16";
        set_routes(supplier, &record, &[office], true).await?;
        assert_eq!(internet.written(), 1, "a range that a group of peers could route is enabled on this peer alone");
        let api = http::Client::hosted(Provider::Netbird, MANAGEMENT_API)?;
        let printers = json!({ "name": "printers", "address": office, "enabled": true, "groups": ["office"] });
        api.submit(Method::PUT, ["networks", "office", "resources", "printers"], Some(&printers)).await?;
        internet.written();
        let refused = set_routes(supplier, &record, &[office], false).await;
        assert_eq!((refused.is_err(), internet.written()), (true, 0), "a range that a group of peers routes is not taken from them");
        supplier.remove(&record, Uuid::new_v4()).await?;
        let remaining = api.get::<Vec<Value>>(["networks"], &[]).await?;
        assert_eq!((supplier.recorded(&record).await?.is_none(), remaining.len()), (true, 1), "a removed peer takes the network of its own routes with it, and no other");
        Ok(())
    })
}
