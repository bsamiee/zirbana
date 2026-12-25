#![feature(nonpoison_mutex, sync_nonpoison)]

#![cfg(target_os = "linux")]

use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use async_trait::async_trait;
use futures::TryStreamExt;
use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, ProviderError, Recorded, Supplier, http};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Internet, Loss, Outcome, Reply, Request, online, reply, swept};
use zirbana_faults::Fault;
use zirbana_mesh_networks::peers::{EnrollmentKeySpec, Peer, Peers};
use zirbana_mesh_networks::{netbird, tailscale};

// --- [FIXTURES] ------------------------------------------------------------------------

fn answer(request: &Request<Bytes>) -> Option<Value> {
    let peer = json!({ "id": "chacbco6lnnbn6cg5s90", "name": "stage-host-1", "ip": "10.64.0.1", "connected": true, "approval_required": false, "disapproval_reason": "", "groups": null });
    let name = format!("web-{}", Uuid::nil().simple());
    let key = |id: &str| json!({ "id": id, "name": name, "description": name, "keyType": "auth", "expires": "2027-01-01T00:00:00Z", "valid": true });
    let routes = json!(["10.0.0.0/16"]);
    let device = json!({ "id": "92960230385", "nodeId": "n292kg92CNTRL", "hostname": "pangolin", "addresses": ["100.87.74.78"], "connectedToControl": true, "enabledRoutes": routes, "advertisedRoutes": routes });
    match request.uri().path() {
        "/api/peers" => Some(json!([peer])),
        "/api/peers/chacbco6lnnbn6cg5s90" => Some(peer),
        "/api/v2/oauth/token" => Some(json!({ "access_token": "tskey-client", "expires_in": 3600 })),
        "/api/v2/tailnet/shop/devices" => Some(json!({ "devices": [device] })),
        "/api/v2/device/n292kg92CNTRL" => Some(device),
        "/api/v2/device/n292kg92CNTRL/routes" => Some(json!({})),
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
                    (peers.create_enrollment_key(&key).await.map(drop), internet.written()),
                    (peers.delete_enrollment_keys(Uuid::nil()).await.map(drop), internet.written()),
                ]
            };
            let answers = internet.losing_writes(line, loss, work).await;
            let is_hidden = answers.iter().any(|(answer, written)| *written > 0 && answer.as_ref().is_err_and(ProviderError::rejected));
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

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn netbird_keeps_its_peers() -> Outcome {
    online(Answers(answer), async |internet| {
        let peers = netbird::Client::connect(Url::parse("https://mesh.example.com/api")?, "token")?;
        keeps_its_peers(internet, &peers, "chacbco6lnnbn6cg5s90").await
    })
}

#[test]
fn tailscale_keeps_its_peers_and_writes_routes_that_differ() -> Outcome {
    online(Answers(answer), async |internet| {
        let peers = tailscale::Client::connect(tailscale::Credential::AccessToken("token"))?.tailnet("shop");
        keeps_its_peers(internet, &peers, "n292kg92CNTRL").await?;
        let supplier: &dyn Supplier<Peer> = &peers;
        let found = supplier.read(Lookup::Id("n292kg92CNTRL")).await?.ok_or("the tailnet lost its device")?;
        let held = Recorded { identity: found.identity, owner: Some(Uuid::new_v4()), account: None };
        internet.written();
        supplier.change(&held, &BTreeMap::from([("10.0.3.7/16".parse()?, true)]), Uuid::new_v4()).await?;
        assert_eq!(internet.written(), 0, "a range that is enabled is not written again");
        supplier.change(&held, &BTreeMap::from([("10.0.0.0/16".parse()?, false)]), Uuid::new_v4()).await?;
        assert_eq!(internet.written(), 1);
        Ok(())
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
fn routes_and_approval_of_others_stay() -> Outcome {
    online(ControlPlane::default(), async |_| {
        let peers = tailscale::Client::connect(tailscale::Credential::AccessToken("token"))?.tailnet("shop");
        let supplier: &dyn Supplier<Peer> = &peers;
        let found = supplier.read(Lookup::Id("n1")).await?.ok_or("the tailnet lost its device")?;
        assert_eq!((found.ready, found.observed.connected), (false, Some(true)), "a device that nobody approved is connected and not ready");
        let held = Recorded { identity: found.identity, owner: Some(Uuid::new_v4()), account: None };
        supplier.change(&held, &BTreeMap::from([("10.0.0.0/16".parse()?, true)]), Uuid::new_v4()).await?;
        let enabled = supplier.require(&held).await?.observed.routes.ok_or("the device lost its routes")?.enabled;
        assert_eq!(enabled, BTreeSet::from(["0.0.0.0/0".parse()?, "10.0.0.0/16".parse()?]), "the exit route somebody else enabled stays");
        Ok(())
    })
}
