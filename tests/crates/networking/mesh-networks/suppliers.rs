#![feature(nonpoison_mutex, sync_nonpoison)]
#![cfg(target_os = "linux")]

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

async fn keeps_its_peers(internet: &Internet, peers: &dyn Peers, id: &str) -> Outcome {
    let supplier: &dyn Supplier<Peer> = peers;
    let found = supplier.read(Lookup::Id(id)).await?.ok_or("the control plane lost its peer")?;
    let (held, groups) = (Recorded { identity: found.identity, owner: Some(Uuid::new_v4()), account: None }, BTreeSet::from(["tag:server".to_owned()]));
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
            let is_hidden = answers.iter().any(|(answer, written)| *written > 0 && answer.as_ref().is_err_and(ProviderError::is_rejected));
            assert!(!is_hidden, "{line} {loss}: a write that reached the control plane counts as refused: {answers:?}");
            Ok(())
        })
        .await?;
    }
    internet.written();
    let elsewhere = peers.delete_enrollment_keys(Uuid::new_v4()).await?;
    assert_eq!((elsewhere, internet.written()), (Vec::new(), 0), "a request that issued no key deletes none");
    Ok(())
}

async fn changed(supplier: &dyn Supplier<Peer>, held: &Recorded, ranges: &[&str], enabled: bool) -> Outcome {
    let change = ranges.iter().map(|range| Ok((range.parse::<IpNet>()?, enabled))).collect::<Outcome<BTreeMap<_, _>>>()?;
    Ok(supplier.change(held, &change, Uuid::new_v4()).await.map(drop)?)
}

async fn enabled(supplier: &dyn Supplier<Peer>, held: &Recorded) -> Outcome<Vec<String>> {
    let routes = supplier.require(held).await?.observed.routes.ok_or("the peer lost its routes")?;
    Ok(routes.enabled.iter().map(ToString::to_string).collect())
}

async fn keeps_the_routes_of_others(internet: &Internet, supplier: &dyn Supplier<Peer>) -> Outcome<Recorded> {
    let found = supplier.read(Lookup::Id("n1")).await?.ok_or("the control plane lost its peer")?;
    assert_eq!((found.ready, found.observed.connected), (false, Some(true)), "a peer that nobody approved is connected and not ready");
    let held = Recorded { identity: found.identity, owner: Some(Uuid::new_v4()), account: None };
    let stated = ["10.0.3.7/16", "10.1.0.0/16"];
    let left = async |(): &()| enabled(supplier, &held).await;
    converges(internet, async || Ok(()), async |()| changed(supplier, &held, &stated, true).await, &left).await?;
    assert_eq!(enabled(supplier, &held).await?, ["0.0.0.0/0", "10.0.0.0/16", "10.1.0.0/16"], "the exit route somebody else enabled stays");
    converges(internet, async || changed(supplier, &held, &stated, true).await, async |()| changed(supplier, &held, &stated, false).await, &left).await?;
    assert_eq!(enabled(supplier, &held).await?, ["0.0.0.0/0"], "the withdrawn ranges alone go");
    changed(supplier, &held, &stated, true).await?;
    assert_eq!(enabled(supplier, &held).await?, ["0.0.0.0/0", "10.0.0.0/16", "10.1.0.0/16"], "a withdrawn range is enabled again");
    Ok(held)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn netbird_keeps_its_peers() -> Outcome {
    online(Answers(answer), async |internet| {
        let peers = netbird::Client::connect(Url::parse("https://mesh.example.com/api")?, "token")?;
        keeps_its_peers(internet, &peers, "chacbco6lnnbn6cg5s90").await
    })
}

#[test]
fn a_netbird_server_without_networks_tells_its_peers_alone() -> Outcome {
    online(Answers(|request| answer(request).filter(|_| !request.uri().path().starts_with("/api/networks"))), async |_| {
        let peers = netbird::Client::connect(Url::parse("https://mesh.example.com/api")?, "token")?;
        let supplier: &dyn Supplier<Peer> = &peers;
        let listed = supplier.list().map_ok(|found| (found.identity.id, found.observed.routes)).try_collect::<Vec<_>>().await?;
        assert_eq!(listed, [("chacbco6lnnbn6cg5s90".to_owned(), None)]);
        Ok(())
    })
}

#[test]
fn tailscale_keeps_its_peers() -> Outcome {
    online(Answers(answer), async |internet| {
        let peers = tailscale::Client::connect(tailscale::Credential::AccessToken("token"))?.tailnet("shop");
        keeps_its_peers(internet, &peers, "n292kg92CNTRL").await
    })
}

#[test]
fn a_failed_grant_is_no_absent_device() -> Outcome {
    online(Answers(|request| answer(request).filter(|_| request.uri().path() != "/api/v2/oauth/token")), async |_| {
        let peers = tailscale::Client::connect(tailscale::Credential::OauthClient { id: "id", secret: "secret" })?.tailnet("shop");
        let supplier: &dyn Supplier<Peer> = &peers;
        assert!(supplier.read(Lookup::Id("n292kg92CNTRL")).await.is_err(), "nothing was asked about the device");
        Ok(())
    })
}

#[derive(Debug, Default)]
struct ControlPlane {
    keys: Mutex<Vec<Value>>,
    grants: Mutex<usize>,
    routes: Mutex<Value>,
}

#[async_trait]
impl Cloud for ControlPlane {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let stated = http::parse::<BTreeMap<String, Value>>(request.body()).unwrap_or_default();
        let stated = |field: &str| stated.get(field).cloned().unwrap_or_default();
        let mut keys = self.keys.lock();
        let mut grants = self.grants.lock();
        let is_ended = *grants < 2 && request.headers().get("authorization").is_some_and(|held| held == "Bearer grant-1");
        let answered = match (request.method().as_str(), request.uri().path().trim_start_matches("/api/v2/")) {
            ("POST", "oauth/token") => {
                *grants += 1;
                json!({ "access_token": format!("grant-{grants}"), "expires_in": 3600 })
            }
            _ if is_ended => return reply(StatusCode::UNAUTHORIZED, "{}"),
            ("GET", "tailnet/shop/keys") => json!({ "keys": *keys }),
            ("POST", "tailnet/shop/keys") => {
                let id = format!("k{}", Uuid::new_v4().simple());
                keys.push(json!({ "keyType": "auth", "id": id, "description": stated("description"), "expires": "2027-01-01T00:00:00Z" }));
                json!({ "id": id, "expires": "2027-01-01T00:00:00Z", "key": "tskey-auth" })
            }
            ("DELETE", path) => {
                keys.retain(|key| !path.ends_with(key["id"].as_str().unwrap_or_default()));
                json!({})
            }
            ("POST", "device/n1/routes") => {
                *self.routes.lock() = stated("routes");
                json!({})
            }
            ("GET", "device/n1") => {
                let enabled = self.routes.lock().clone();
                json!({ "nodeId": "n1", "hostname": "web", "addresses": [], "connectedToControl": true, "authorized": false, "enabledRoutes": enabled, "advertisedRoutes": enabled })
            }
            _ => return reply(StatusCode::NOT_FOUND, "{}"),
        };
        reply(StatusCode::OK, answered.to_string())
    }

    async fn reset(&self) -> Outcome {
        (*self.keys.lock(), *self.grants.lock()) = (Vec::new(), 0);
        *self.routes.lock() = json!(["0.0.0.0/0"]);
        Ok(())
    }
}

#[test]
fn an_enrollment_survives_a_lost_answer_and_an_ended_grant() -> Outcome {
    online(ControlPlane::default(), async |internet| {
        let groups = BTreeSet::from(["tag:server".to_owned()]);
        swept(Fault::Unanswered, async |line| {
            internet.reset().await?;
            let peers = tailscale::Client::connect(tailscale::Credential::OauthClient { id: "id", secret: "secret" })?.tailnet("shop");
            let spec = EnrollmentKeySpec { request: Uuid::new_v4(), description: "web", groups: &groups, lifetime: Duration::from_mins(10), ephemeral: false };
            let first = internet.losing_writes(line, Loss::Closed, peers.create_enrollment_key(&spec)).await;
            let issued = peers.create_enrollment_key(&spec).await?;
            let held = peers.enrollment_keys().await?;
            assert_eq!(held.iter().map(|key| &key.id).collect::<Vec<_>>(), [&issued.id], "{line}: the key nobody received is gone, after {:?}", first.err());
            assert_eq!(peers.delete_enrollment_keys(spec.request).await?.len(), 1);
            Ok(())
        })
        .await
    })
}

#[test]
fn tailscale_keeps_the_routes_of_others() -> Outcome {
    online(ControlPlane::default(), async |internet| {
        let peers = tailscale::Client::connect(tailscale::Credential::AccessToken("token"))?.tailnet("shop");
        keeps_the_routes_of_others(internet, &peers).await.map(drop)
    })
}

#[derive(Debug, Default)]
struct Management(Mutex<BTreeMap<String, Value>>);

impl Management {
    fn listed(objects: &BTreeMap<String, Value>, collection: &str) -> Vec<Value> {
        let inside = objects.iter().filter(|(path, _)| path.rsplit_once('/').is_some_and(|(parent, _)| parent == collection));
        inside.map(|(path, object)| Self::shown(objects, path, object)).collect()
    }

    fn shown(objects: &BTreeMap<String, Value>, path: &str, object: &Value) -> Value {
        let mut ends = path.rsplit('/');
        let id = ("id", ends.next().into());
        let joined = match ends.next() {
            Some("resources") => {
                let groups = object.get("groups").and_then(Value::as_array).into_iter().flatten();
                Some(("groups", groups.map(|group| json!({ "id": group })).collect()))
            }
            Some("networks") => Some(("routers", Self::listed(objects, &format!("{path}/routers")).iter().filter_map(|router| router.get("id").cloned()).collect())),
            _ => None,
        };
        let stated = object.as_object().into_iter().flatten().map(|(field, value)| (field.as_str(), value.clone()));
        stated.chain([id]).chain(joined).collect()
    }
}

#[async_trait]
impl Cloud for Management {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let mut objects = self.0.lock();
        let path = request.uri().path().trim_start_matches("/api/").to_owned();
        let stated = http::parse::<Value>(request.body()).unwrap_or_default();
        let is_routed = |id: &str| objects.iter().any(|(held, object)| held.contains("/routers/") && object.get("peer").and_then(Value::as_str) == Some(id));
        let answered: Value = match (request.method().as_str(), path.as_str()) {
            ("GET", "networks/routers") => {
                let routers = objects.iter().filter(|(held, _)| held.contains("/routers/"));
                routers.map(|(held, router)| Self::shown(&objects, held, router)).collect()
            }
            ("GET", path) => match objects.get(path) {
                Some(object) => Self::shown(&objects, path, object),
                None if path.starts_with("peers/") => return reply(StatusCode::NOT_FOUND, "{}"),
                None => Self::listed(&objects, path).into(),
            },
            ("POST", collection) => {
                if collection.ends_with("/resources") && objects.values().any(|held| held.get("name") == stated.get("name")) {
                    return reply(StatusCode::UNPROCESSABLE_ENTITY, "{}");
                }
                let made = format!("{collection}/made-{}", objects.len());
                let shown = Self::shown(&objects, &made, &stated);
                objects.insert(made, stated);
                shown
            }
            ("PUT", path) if path.starts_with("routes/") && stated.get("domains").is_some() => return reply(StatusCode::UNPROCESSABLE_ENTITY, "{}"),
            ("PUT", path) => {
                objects.insert(path.to_owned(), stated.clone());
                stated
            }
            ("DELETE", path) if path.strip_prefix("peers/").is_some_and(is_routed) => return reply(StatusCode::PRECONDITION_FAILED, "{}"),
            ("DELETE", path) => {
                let inside = format!("{path}/");
                objects.retain(|held, _| held != path && !held.starts_with(&inside));
                json!({})
            }
            _ => return reply(StatusCode::NOT_FOUND, "{}"),
        };
        reply(StatusCode::OK, answered.to_string())
    }

    async fn reset(&self) -> Outcome {
        let peer = json!({ "name": "web", "ip": "10.64.0.1", "connected": true, "approval_required": true, "groups": [{ "id": "servers" }] });
        let route = json!({ "network_id": "exit", "description": "", "domains": [], "metric": 9999, "masquerade": true, "keep_route": false, "groups": ["all"] });
        let route = |stated: Value| -> Value { [&route, &stated].into_iter().filter_map(Value::as_object).flatten().map(|(field, value)| (field.clone(), value.clone())).collect() };
        let resource = json!({ "name": "printers", "description": "", "type": "subnet", "address": "10.9.0.0/16", "enabled": false, "groups": ["office"] });
        *self.0.lock() = BTreeMap::from([
            ("peers/n1".to_owned(), peer),
            ("routes/exit".to_owned(), route(json!({ "network": "0.0.0.0/0", "peer": "n1", "enabled": true }))),
            ("routes/names".to_owned(), route(json!({ "network": "192.0.2.0/32", "domains": ["example.com"], "peer": "n1", "enabled": true }))),
            ("networks/office".to_owned(), json!({ "name": "office" })),
            ("networks/office/resources/printers".to_owned(), resource),
            ("networks/office/routers/n1".to_owned(), json!({ "peer": "", "peer_groups": ["servers"], "metric": 1, "masquerade": true, "enabled": true })),
        ]);
        Ok(())
    }
}

#[test]
fn netbird_keeps_the_routes_of_others() -> Outcome {
    online(Management::default(), async |internet| {
        let peers = netbird::Client::connect(Url::parse("https://mesh.example.com/api")?, "token")?;
        let supplier: &dyn Supplier<Peer> = &peers;
        let held = keeps_the_routes_of_others(internet, supplier).await?;
        internet.written();
        changed(supplier, &held, &["0.0.0.0/0"], false).await?;
        changed(supplier, &held, &["0.0.0.0/0"], true).await?;
        assert_eq!(internet.written(), 2, "the older route is switched where it stands");
        let office = ["10.9.0.0/16"];
        changed(supplier, &held, &office, true).await?;
        assert_eq!(internet.written(), 1, "a range that a group of peers could route is enabled on this peer alone");
        let api = http::Client::new(Provider::Netbird, http::client()?, Url::parse("https://mesh.example.com/api")?)?;
        let printers = json!({ "name": "printers", "address": office[0], "enabled": true, "groups": ["office"] });
        api.submit(Method::PUT, ["networks", "office", "resources", "printers"], Some(&printers)).await?;
        internet.written();
        let refused = changed(supplier, &held, &office, false).await;
        assert_eq!((refused.is_err(), internet.written()), (true, 0), "a range that a group of peers routes is not taken from them");
        supplier.remove(&held, Uuid::new_v4()).await?;
        let left = api.get::<Vec<Value>>(["networks"], &[]).await?;
        assert_eq!((supplier.recorded(&held).await?.is_none(), left.len()), (true, 1), "a removed peer takes the network of its own routes with it, and no other");
        Ok(())
    })
}
