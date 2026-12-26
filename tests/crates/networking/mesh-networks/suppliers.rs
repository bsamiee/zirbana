#![feature(nonpoison_mutex, sync_nonpoison)]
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
use zirbana_accounts::{Lookup, Provider, ProviderError, Recorded, Supplier, http};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Internet, Loss, Outcome, Reply, Request, converges, online, reply, swept};
use zirbana_faults::Fault;
use zirbana_mesh_networks::peers::{EnrollmentKeySpec, Peer, Peers};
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
        "/api/v2/tailnet/shop/keys" if request.method() == "GET" => Some(json!({ "keys": [key("k1"), key("k2"), { "id": "k3", "keyType": "client" }] })),
        "/api/setup-keys" | "/api/v2/tailnet/shop/keys" => Some(json!({ "id": "k123456CNTRL", "expires": "2027-01-01T00:00:00Z", "key": "tskey-auth" })),
        _ => None,
    }
}

async fn interrupt_requests(internet: &Internet, peers: &dyn Peers, id: &str) -> Outcome {
    let supplier: &dyn Supplier<Peer> = peers;
    let found = supplier.read(Lookup::Id(id)).await?.ok_or("the control plane lost its peer")?;
    let held = supplier.record(found.identity, Some(Uuid::new_v4())).await?;
    let groups = BTreeSet::from(["tag:server".to_owned()]);
    let change = BTreeMap::from([("10.1.0.0/16".parse()?, true)]);
    let key = EnrollmentKeySpec { request: Uuid::new_v4(), description: "web", groups: &groups, lifetime: Duration::from_hours(24), ephemeral: false };
    for (fault, loss) in Loss::EVERY {
        swept(fault, async |line| {
            let reads = async { (supplier.read(Lookup::Id(id)).await, supplier.discover().try_collect::<Vec<_>>().await) };
            let (read, listed) = internet.losing(line, loss, reads).await;
            assert!(!matches!(read, Ok(None)) && listed.as_ref().map_or(true, |listed| listed.len() == 1), "{line} {loss}: a failed read shows {read:?} and {listed:?}");
            Ok(())
        })
        .await?;
        swept(fault, async |line| {
            internet.written();
            let work = async {
                [
                    (supplier.remove(&held, Uuid::new_v4()).await.map(drop), internet.written()),
                    (supplier.change(&held, &change, Uuid::new_v4()).await.map(drop), internet.written()),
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

async fn set_routes(supplier: &dyn Supplier<Peer>, held: &Recorded, ranges: &[&str], enabled: bool) -> Outcome {
    let change = ranges.iter().map(|range| range.parse::<IpNet>().map(|prefix| (prefix, enabled))).collect::<Result<BTreeMap<_, _>, _>>()?;
    supplier.change(held, &change, Uuid::new_v4()).await?;
    Ok(())
}

async fn preserves_unrelated_routes(internet: &Internet, supplier: &dyn Supplier<Peer>) -> Outcome<Recorded> {
    let found = supplier.read(Lookup::Id("n1")).await?.ok_or("the control plane lost its peer")?;
    assert_eq!((found.ready, found.observed.connected), (false, Some(true)), "a peer that nobody approved is connected and not ready");
    let held = supplier.record(found.identity, Some(Uuid::new_v4())).await?;
    let ranges = ["10.0.3.7/16", "10.1.0.0/16"];
    let all = ["0.0.0.0/0", "10.0.0.0/16", "10.1.0.0/16"];
    let enabled = async |(): &()| -> Outcome<Vec<String>> {
        let routes = supplier.require(&held).await?.observed.routes.ok_or("the peer lost its routes")?;
        Ok(routes.enabled.iter().map(ToString::to_string).collect())
    };
    let advertise = async || set_routes(supplier, &held, &ranges, true).await;
    converges(internet, async || Ok(()), async |()| advertise().await, &enabled).await?;
    assert_eq!(enabled(&()).await?, all, "the exit route somebody else enabled stays");
    converges(internet, &advertise, async |()| set_routes(supplier, &held, &ranges, false).await, &enabled).await?;
    assert_eq!(enabled(&()).await?, ["0.0.0.0/0"], "the withdrawn ranges alone go");
    advertise().await?;
    assert_eq!(enabled(&()).await?, all, "a withdrawn range is enabled again");
    Ok(held)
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
            ("GET", "tailnet/shop/keys") => json!({ "keys": *self.keys.lock() }),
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
        let stated = object.as_object().into_iter().flatten().map(|(field, value)| (field.as_str(), value.clone()));
        stated.chain([id]).chain(joined).collect()
    }
}

#[async_trait]
impl Cloud for ManagementApi {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let mut objects = self.0.lock();
        let path = request.uri().path().trim_start_matches("/api/");
        let body = http::parse::<Value>(request.body()).unwrap_or_default();
        let is_routed = |id: &str| objects.iter().any(|(held, object)| held.contains("/routers/") && object.get("peer").and_then(Value::as_str) == Some(id));
        let response = match (request.method().as_str(), path) {
            ("GET", "networks/routers") => {
                let routers = objects.iter().filter(|(held, _)| held.contains("/routers/"));
                routers.map(|(held, router)| Self::response(&objects, held, router)).collect()
            }
            ("GET", path) => match objects.get(path) {
                Some(object) => Self::response(&objects, path, object),
                None if path.starts_with("peers/") => return reply(StatusCode::NOT_FOUND, "{}"),
                None => Self::list(&objects, path).into(),
            },
            ("POST", collection) if collection.ends_with("/resources") && objects.values().any(|held| held.get("name") == body.get("name")) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "{}"),
            ("POST", collection) => {
                let created = format!("{collection}/made-{}", objects.len());
                let shown = Self::response(&objects, &created, &body);
                objects.insert(created, body);
                shown
            }
            ("PUT", path) if path.starts_with("routes/") && body.get("domains").is_some() => return reply(StatusCode::UNPROCESSABLE_ENTITY, "{}"),
            ("PUT", path) => {
                objects.insert(path.to_owned(), body.clone());
                body
            }
            ("DELETE", path) if path.strip_prefix("peers/").is_some_and(is_routed) => return reply(StatusCode::PRECONDITION_FAILED, "{}"),
            ("DELETE", path) => {
                let inside = format!("{path}/");
                objects.retain(|held, _| held != path && !held.starts_with(&inside));
                json!({})
            }
            _ => return reply(StatusCode::NOT_FOUND, "{}"),
        };
        reply(StatusCode::OK, response.to_string())
    }

    async fn reset(&self) -> Outcome {
        let peer = json!({ "name": "web", "ip": "10.64.0.1", "connected": true, "approval_required": true, "groups": [{ "id": "servers" }] });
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
        let listed = supplier.list().map_ok(|found| (found.identity.id, found.observed.routes)).try_collect::<Vec<_>>().await?;
        assert_eq!(listed, [("chacbco6lnnbn6cg5s90".to_owned(), None)], "a peer remains visible without the networks API");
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
fn tailscale_replaces_an_unconfirmed_key_after_grant_expiry() -> Outcome {
    online(Tailnet::default(), async |internet| {
        let groups = BTreeSet::from(["tag:server".to_owned()]);
        swept(Fault::Unanswered, async |line| {
            internet.reset().await?;
            let peers = tailscale::Client::connect(OAUTH_CLIENT)?.tailnet("shop");
            let spec = EnrollmentKeySpec { request: Uuid::new_v4(), description: "web", groups: &groups, lifetime: Duration::from_mins(10), ephemeral: false };
            let first = internet.losing_writes(line, Loss::Closed, peers.create_enrollment_key(&spec)).await;
            let issued = peers.create_enrollment_key(&spec).await?;
            let held = peers.enrollment_keys().await?;
            assert_eq!(held.iter().map(|key| &key.id).collect::<Vec<_>>(), [&issued.id], "{line}: the key nobody received is gone, after {:?}", first.err());
            assert_eq!(peers.delete_enrollment_keys(spec.request).await?, held, "{line} revokes the replacement key");
            Ok(())
        })
        .await
    })
}

#[test]
fn tailscale_preserves_unrelated_routes() -> Outcome {
    online(Tailnet::default(), async |internet| preserves_unrelated_routes(internet, &tailscale::Client::connect(tailscale::Credential::AccessToken("token"))?.tailnet("shop")).await.map(drop))
}

#[test]
fn netbird_preserves_unrelated_routes() -> Outcome {
    online(ManagementApi::default(), async |internet| {
        let supplier: &dyn Supplier<Peer> = &netbird::Client::connect(Url::parse(MANAGEMENT_API)?, "token")?;
        let held = preserves_unrelated_routes(internet, supplier).await?;
        internet.written();
        set_routes(supplier, &held, &["0.0.0.0/0"], false).await?;
        set_routes(supplier, &held, &["0.0.0.0/0"], true).await?;
        assert_eq!(internet.written(), 2, "the older route is switched where it stands");
        let office = "10.9.0.0/16";
        set_routes(supplier, &held, &[office], true).await?;
        assert_eq!(internet.written(), 1, "a range that a group of peers could route is enabled on this peer alone");
        let api = http::Client::hosted(Provider::Netbird, MANAGEMENT_API)?;
        let printers = json!({ "name": "printers", "address": office, "enabled": true, "groups": ["office"] });
        api.submit(Method::PUT, ["networks", "office", "resources", "printers"], Some(&printers)).await?;
        internet.written();
        let refused = set_routes(supplier, &held, &[office], false).await;
        assert_eq!((refused.is_err(), internet.written()), (true, 0), "a range that a group of peers routes is not taken from them");
        supplier.remove(&held, Uuid::new_v4()).await?;
        let remaining = api.get::<Vec<Value>>(["networks"], &[]).await?;
        assert_eq!((supplier.recorded(&held).await?.is_none(), remaining.len()), (true, 1), "a removed peer takes the network of its own routes with it, and no other");
        Ok(())
    })
}
