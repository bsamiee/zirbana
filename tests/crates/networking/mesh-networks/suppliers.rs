#![cfg(target_os = "linux")]

use core::time::Duration;
use std::collections::BTreeSet;

use futures::TryStreamExt;
use reqwest::Url;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, ProviderError, Recorded, Supplier};
use zirbana_accounts_tests::{Answers, Bytes, Internet, Loss, Outcome, Request, online, swept};
use zirbana_mesh_networks::peers::{EnrollmentId, EnrollmentKeySpec, Peer, Peers};
use zirbana_mesh_networks::{netbird, tailscale};

// --- [FIXTURES] ------------------------------------------------------------------------

fn answer(request: &Request<Bytes>) -> Option<Value> {
    let peer = json!({ "id": "chacbco6lnnbn6cg5s90", "name": "stage-host-1", "ip": "10.64.0.1", "ipv6": "", "connected": true });
    let routes = json!(["10.0.0.0/16"]);
    let device = json!({ "id": "92960230385", "nodeId": "n292kg92CNTRL", "hostname": "pangolin", "addresses": ["100.87.74.78"], "connectedToControl": true, "enabledRoutes": routes, "advertisedRoutes": routes });
    match request.uri().path() {
        "/api/peers" => Some(json!([peer])),
        "/api/peers/chacbco6lnnbn6cg5s90" => Some(peer),
        "/api/v2/oauth/token" => Some(json!({ "access_token": "tskey-client", "expires_in": 3600 })),
        "/api/v2/tailnet/shop/devices" => Some(json!({ "devices": [device] })),
        "/api/v2/device/n292kg92CNTRL" => Some(device),
        "/api/v2/device/n292kg92CNTRL/routes" => Some(json!({})),
        "/api/setup-keys" | "/api/v2/tailnet/shop/keys" => Some(json!({ "id": "k123456CNTRL", "expires": "2027-01-01T00:00:00Z", "key": "tskey-auth" })),
        _ => None,
    }
}

async fn keeps_its_peers(internet: &Internet, peers: &dyn Peers, id: &str) -> Outcome {
    let supplier: &dyn Supplier<Peer> = peers;
    let found = supplier.read(Lookup::Id(id)).await?.ok_or("the control plane lost its peer")?;
    let (held, groups) = (Recorded { identity: found.identity, owner: Some(Uuid::new_v4()) }, BTreeSet::from(["server".to_owned()]));
    let key = EnrollmentKeySpec { description: "web", groups: &groups, lifetime: Duration::from_hours(24), ephemeral: false };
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
            let work = async { [supplier.remove(&held, Uuid::new_v4()).await.map(drop), peers.create_enrollment_key(&key).await.map(drop)] };
            let answers = internet.losing_writes(line, loss, work).await;
            let told = answers.iter().filter(|answer| !answer.as_ref().is_err_and(ProviderError::rejected)).count();
            assert!(told >= internet.written(), "{line} {loss}: a write that reached the control plane counts as refused: {answers:?}");
            Ok(())
        })
        .await?;
    }
    internet.written();
    let elsewhere = peers.delete_enrollment_key(&EnrollmentId { network: "another".to_owned(), id: "k123456CNTRL".to_owned() }).await;
    assert_eq!((elsewhere.is_err_and(|error| error.rejected()), internet.written()), (true, 0), "a key of another network stays");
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
        let held = Recorded { identity: found.identity, owner: Some(Uuid::new_v4()) };
        internet.written();
        supplier.change(&held, &BTreeSet::from(["10.0.3.7/16".parse()?]), Uuid::new_v4()).await?;
        assert_eq!(internet.written(), 0, "a range that is enabled is not written again");
        supplier.change(&held, &BTreeSet::new(), Uuid::new_v4()).await?;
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
