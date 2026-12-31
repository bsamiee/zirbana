use core::{assert_matches, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::TryStreamExt;
use ipnet::IpNet;
use reqwest::Method;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Condition, Lookup, ObjectReference, Observation, ProviderError, Refusal, Resource, Supplier};
use zirbana_accounts_tests::{Answers, Bytes, Internet, Outcome, Request, converges, online};
use zirbana_mesh_networks::peers::{Change, Peer, Routes};

use crate::netbird::{self, ManagementApi};
use crate::tailscale::{ControlPlane, device, tailnet};

// --- [FIXTURES] ------------------------------------------------------------------------

const ROUTER: &str = "n1";

fn discovery(request: &Request<Bytes>) -> Option<Value> {
    let peer = json!({ "id": ROUTER, "name": "router", "ip": "10.64.0.1", "connected": true, "approval_required": false, "disapproval_reason": "", "groups": null });
    match request.uri().path() {
        "/api/peers" => Some(json!([peer])),
        "/api/peers/n1" => Some(peer),
        "/api/routes" => Some(json!([])),
        _ => None,
    }
}

async fn recorded(supplier: &dyn Supplier<Peer>) -> Outcome<ObjectReference> {
    let observation = supplier.read(Lookup::Id(ROUTER)).await?.ok_or("the control plane lost its peer")?;
    Ok(supplier.record(&observation, Some(Uuid::new_v4())).await?)
}

async fn set_routes(supplier: &dyn Supplier<Peer>, record: &ObjectReference, ranges: &[&str], enabled: bool) -> Outcome {
    let change = ranges.iter().map(|range| range.parse::<IpNet>().map(|prefix| (prefix, enabled))).collect::<Result<BTreeMap<_, _>, _>>()?;
    supplier.change(record, &Change::Routes(change), Uuid::new_v4()).await?;
    Ok(())
}

async fn preserves_unrelated_routes(internet: &Internet, supplier: &dyn Supplier<Peer>) -> Outcome<ObjectReference> {
    let record = recorded(supplier).await?;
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

fn with_management_api(test: impl AsyncFnOnce(&Internet, &ManagementApi) -> Outcome) -> Outcome {
    let site = ManagementApi { is_near: true, ..ManagementApi::default() };
    online(site.clone(), async |internet| test(internet, &site).await)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ROUTES]

#[rstest]
#[case::withdrawn_and_enabled(&[("10.0.0.0/16", false), ("10.0.0.1/16", true)], Err(Refusal::Invalid("one prefix cannot be enabled and withdrawn together")))]
#[case::host_bits_of_an_enabled_range(&[("10.9.0.7/16", false)], Ok(Some(&["0.0.0.0/0"][..])))]
#[case::range_that_was_not_enabled(&[("10.1.0.0/16", false)], Ok(None))]
fn edits_apply_to_whole_prefixes(#[case] edits: &[(&str, bool)], #[case] want: Result<Option<&[&str]>, Refusal>) -> Outcome {
    let routes = Routes { advertised: BTreeSet::new(), enabled: BTreeSet::from(["0.0.0.0/0".parse()?, "10.9.0.0/16".parse()?]) };
    let edits = edits.iter().map(|(range, enabled)| Ok((range.parse()?, *enabled))).collect::<Result<BTreeMap<IpNet, bool>, ipnet::AddrParseError>>()?;
    let peer = Peer { addresses: BTreeSet::new(), groups: BTreeSet::new(), connected: None, approved: true, expires: None, routes: Some(routes) };
    let comparison = Peer::compare(&Observation::new(ROUTER, ROUTER, None, Condition::Ready, peer), &Change::Routes(edits), ());
    let changed = comparison.differences.into_iter().map(|difference| difference.desired).collect::<Vec<_>>();
    assert_eq!(comparison.refusal.map_or(Ok(changed), Err), want.map(|ranges| ranges.into_iter().map(|ranges| json!(ranges)).collect()));
    Ok(())
}

#[test]
fn tailscale_preserves_unrelated_routes() -> Outcome {
    let site = ControlPlane { devices: vec![device(ROUTER, "100.64.0.1")], is_near: true, ..ControlPlane::default() };
    online(site, async |internet| preserves_unrelated_routes(internet, &tailnet()?).await.map(drop))
}

#[test]
fn netbird_preserves_unrelated_routes() -> Outcome {
    with_management_api(async |internet, _| {
        let supplier: &dyn Supplier<Peer> = &netbird::client()?;
        let record = preserves_unrelated_routes(internet, supplier).await?;
        internet.written();
        set_routes(supplier, &record, &["0.0.0.0/0"], false).await?;
        set_routes(supplier, &record, &["0.0.0.0/0"], true).await?;
        assert_eq!(internet.written(), 2, "the older route is switched where it stands");
        let office = "10.9.0.0/16";
        set_routes(supplier, &record, &[office], true).await?;
        assert_eq!(internet.written(), 1, "a range that a group of peers could route is enabled on this peer alone");
        let printers = json!({ "name": "printers", "address": office, "enabled": true, "groups": ["office"] });
        netbird::api()?.submit(Method::PUT, ["networks", "office", "resources", "printers"], Some(&printers)).await?;
        internet.written();
        let withdrawn = BTreeMap::from([(office.parse()?, false)]);
        assert_matches!(supplier.change(&record, &Change::Routes(withdrawn), Uuid::new_v4()).await, Err(ProviderError::Refused { .. }), "a group of peers routes it");
        assert_eq!(internet.written(), 0, "a range that a group of peers routes is not taken from them");
        Ok(())
    })
}

// --- [DISCOVERY]

#[test]
fn netbird_lists_peers_without_the_networks_api() -> Outcome {
    online(Answers(discovery), async |_| {
        let supplier: &dyn Supplier<Peer> = &netbird::client()?;
        let peers = supplier.list().map_ok(|observation| (observation.identity.id, observation.observed.routes)).try_collect::<Vec<_>>().await?;
        assert_eq!(peers, [(ROUTER.to_owned(), None)], "a peer remains visible without the networks API");
        Ok(())
    })
}

#[test]
fn a_network_deleted_during_discovery_leaves_other_netbird_routes_visible() -> Outcome {
    let listed = Answers(|request| match request.uri().path() {
        "/api/networks" => Some(json!([
            { "id": "gone", "name": "gone", "routers": ["missing"] },
            { "id": "leaving", "name": "leaving", "routers": ["old"], "resources": ["taken"] },
            { "id": "office", "name": "office", "routers": ["current"], "resources": ["printers"] }
        ])),
        "/api/networks/routers" => Some(json!([{ "id": "old", "peer": ROUTER, "enabled": true }, { "id": "current", "peer": ROUTER, "enabled": true }])),
        "/api/networks/resources" => Some(json!([{ "id": "printers", "name": "printers", "address": "10.9.0.0/16", "enabled": true }])),
        _ => discovery(request),
    });
    online(listed, async |_| {
        let supplier: &dyn Supplier<Peer> = &netbird::client()?;
        let peer = supplier.read(Lookup::Id(ROUTER)).await?.ok_or("missing peer")?;
        let routes = peer.observed.routes.ok_or("the office routes were lost with an unrelated network")?;
        assert_eq!(routes.enabled, BTreeSet::from(["10.9.0.0/16".parse::<IpNet>()?]));
        Ok(())
    })
}

// --- [APPROVAL]

#[test]
fn approval_changes_preserve_peer_settings_and_resume_without_another_write() -> Outcome {
    with_management_api(async |internet, _| {
        let supplier: &dyn Supplier<Peer> = &netbird::client()?;
        let (reference, within) = (recorded(supplier).await?, Duration::from_mins(1));
        for approved in [false, true] {
            let request = Uuid::new_v4();
            let change = Change::Approval(approved);
            internet.written();
            let first = supplier.settle(&reference, &change, request, within).await?;
            let second = supplier.settle(&reference, &change, request, within).await?;
            assert_eq!((first.is_ready(), second.is_ready(), internet.written()), (approved, approved, 1), "only an approved peer can route traffic");
        }
        Ok(())
    })
}

// --- [REMOVAL]

#[test]
fn removing_a_peer_reclaims_all_its_own_route_networks() -> Outcome {
    with_management_api(async |_, _| {
        let api = netbird::api()?;
        let network = json!({ "name": ROUTER, "description": "Routes for peer n1" });
        for _ in 0..2 {
            let created = api.write::<Value>(Method::POST, ["networks"], &network).await?;
            let id = created.get("id").and_then(Value::as_str).ok_or("missing network")?;
            api.submit(Method::POST, ["networks", id, "routers"], Some(&json!({ "peer": ROUTER, "enabled": true }))).await?;
        }
        let supplier: &dyn Supplier<Peer> = &netbird::client()?;
        supplier.remove(&recorded(supplier).await?, Uuid::new_v4()).await?;
        let networks = api.get::<Vec<Value>>(["networks"], &[]).await?;
        let names = networks.iter().filter_map(|network| network.get("name")?.as_str()).collect::<Vec<_>>();
        assert_eq!(names, ["office"], "an unrelated network must remain");
        Ok(())
    })
}

#[test]
fn a_peer_that_a_policy_of_the_team_names_is_not_removed() -> Outcome {
    with_management_api(async |internet, site| {
        let named = json!({ "name": "Backups", "enabled": true, "action": "accept", "bidirectional": true, "protocol": "all", "destinationResource": { "type": "peer", "id": ROUTER } });
        site.state.lock().objects.insert("policies/backup".to_owned(), json!({ "name": "Backups", "enabled": true, "rules": [named] }));
        let supplier: &dyn Supplier<Peer> = &netbird::client()?;
        let record = recorded(supplier).await?;
        assert_matches!(supplier.remove(&record, Uuid::new_v4()).await, Err(ProviderError::Refused { .. }), "NetBird would delete the policy with the peer");
        assert_eq!(internet.written(), 0, "the control plane received no change");
        Ok(())
    })
}
