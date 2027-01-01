use core::net::{IpAddr, Ipv4Addr};
use core::time::Duration;

use ipnet::IpNet;
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, ObjectReference, ProviderError};
use zirbana_accounts_tests::{Bytes, Objects, Outcome, Request, converges};
use zirbana_mesh_networks::peers::Change;

use crate::fixtures::{ControlPlane, NETBIRD, ROUTER, TAILSCALE, peer, rule};

// --- [VALUES] --------------------------------------------------------------------------

const EXIT: IpNet = range([0, 0, 0, 0], 0);
const OFFICE: IpNet = range([10, 9, 0, 0], 16);
const SHOP: [IpNet; 3] = [EXIT, range([10, 0, 3, 7], 16), range([10, 1, 0, 0], 16)];

const WITHIN: Duration = Duration::from_mins(10);
const PRINTERS: &str = "networks/office/resources/printers";

// --- [FIXTURES] ------------------------------------------------------------------------

const fn range([first, second, third, fourth]: [u8; 4], length: u8) -> IpNet { IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(first, second, third, fourth)), length) }
fn routes(ranges: &[IpNet]) -> Change { Change::Routes(ranges.iter().copied().collect()) }

fn delete_network(request: &Request<Bytes>) -> Option<Request<Bytes>> {
    let is_next = request.uri().path().ends_with("/networks/routers");
    is_next.then(|| Request::delete("/api/networks/leaving").body(Bytes::new()).ok()).flatten()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::enabled(vec![], routes(&SHOP), true, &SHOP)]
#[case::withdrawn(vec![routes(&SHOP)], routes(&[EXIT]), true, &[EXIT])]
#[case::enabled_again(vec![routes(&SHOP), routes(&[EXIT])], routes(&SHOP), true, &SHOP)]
#[case::one_that_others_could_route(vec![], routes(&[EXIT, OFFICE]), true, &[EXIT, OFFICE])]
#[case::one_that_somebody_enabled(vec![], routes(&[]), true, &[])]
#[case::one_that_somebody_once_enabled(vec![routes(&[])], routes(&[EXIT]), true, &[EXIT])]
#[case::approval_that_is_withdrawn(vec![], Change::Approval(false), false, &[EXIT])]
#[case::approval_that_is_given(vec![Change::Approval(false)], Change::Approval(true), true, &[EXIT])]
fn a_change_of_a_peer_leaves_everything_else_as_it_was(
    #[values(TAILSCALE, NETBIRD)] plane: ControlPlane,
    #[case] former: Vec<Change>,
    #[case] change: Change,
    #[case] is_ready: bool,
    #[case] enabled: &[IpNet],
) -> Outcome {
    plane.opened(async |world| {
        let supplier = world.supplier()?;
        let stage = async || -> Outcome<ObjectReference> {
            let router = world.router().await?;
            for change in &former {
                supplier.change(&router, change, Uuid::new_v4(), WITHIN).await?;
            }
            Ok(router)
        };
        let run = async |router: &ObjectReference| -> Outcome { Ok(supplier.change(router, &change, Uuid::new_v4(), WITHIN).await.map(drop)?) };
        let observe = async |router: &ObjectReference| -> Outcome<_> {
            let router = supplier.require(router).await?;
            Ok((router.is_ready(), router.observed.routes.map(|routes| routes.enabled)))
        };
        converges(world.internet, stage, run, &observe).await?;
        assert_eq!(observe(&world.router().await?).await?, (is_ready, Some(enabled.iter().map(IpNet::trunc).collect())));
        let is_on = |place: &str| world.shelf.change(|objects| objects.get(place).map(|route| route["enabled"] == true));
        assert!(is_on("routes/exit").is_none_or(|is_on| is_on == enabled.contains(&EXIT)), "an older route is switched where it stands");
        assert_ne!(is_on(PRINTERS), Some(true), "a range is enabled on this peer alone");
        Ok(())
    })
}

#[rstest]
#[case::takes_a_range_from_a_group(PRINTERS, json!({}), routes(&[EXIT]))]
#[case::removes_a_router_of_the_team("networks/office/routers/n1", json!({ "peer": ROUTER }))]
#[case::removes_an_exit_node("exit-nodes/berlin", json!({ "name": "Berlin", "peers": [{ "peer_id": ROUTER }] }))]
#[case::removes_the_target_of_a_service("reverse-proxies/services/shop", json!({ "name": "Shop", "targets": [{ "target_id": ROUTER }] }))]
#[case::removes_a_peer_of_a_policy("policies/backup", json!({ "rules": [rule(&json!({ "protocol": "all", "destinationResource": peer(ROUTER) }))] }))]
fn nothing_is_sent_to_netbird_for_a_change_that(#[case] place: &str, #[case] object: Value, #[case(opt)] change: Option<Change>) -> Outcome {
    NETBIRD.opened(async |world| {
        world.shelf.change(|objects| objects.stock(place, &object));
        let (supplier, router, request) = (world.supplier()?, world.router().await?, Uuid::new_v4());
        let answer = match &change {
            Some(change) => supplier.change(&router, change, request, WITHIN).await.map(drop),
            None => supplier.remove(&router, request, WITHIN).await.map(drop),
        };
        assert!(matches!(answer, Err(ProviderError::Refused { .. })) && world.internet.written() == 0, "{answer:?}");
        Ok(())
    })
}

#[test]
fn a_removed_peer_takes_all_its_own_route_networks_along_wherever_a_request_is_lost() -> Outcome {
    NETBIRD.opened(async |world| {
        let stage = async || {
            world.shelf.change(|objects| {
                for id in ["first", "second"] {
                    objects.stock(&format!("networks/{id}"), &json!({ "name": ROUTER, "description": format!("Routes for peer {ROUTER}") }));
                    objects.stock(&format!("networks/{id}/routers/{id}"), &json!({ "peer": ROUTER }));
                }
            });
            world.router().await
        };
        let run = async |router: &ObjectReference| -> Outcome { Ok(world.supplier()?.remove(router, Uuid::new_v4(), WITHIN).await.map(drop)?) };
        let left = || (world.names(), world.shelf.change(|objects| objects.rows("networks").map(|(network, _)| network.clone()).collect::<Vec<_>>()));
        converges(world.internet, stage, run, async |_: &ObjectReference| Ok(left())).await?;
        assert_eq!(left(), (vec!["data".to_owned()], vec!["networks/office".to_owned()]));
        Ok(())
    })
}

#[rstest]
#[case::a_server_without_networks(NETBIRD, |objects: &mut Objects| objects.hide("networks", StatusCode::NOT_FOUND), None)]
#[case::a_network_that_somebody_deletes_meanwhile(ControlPlane { rival: delete_network, ..NETBIRD }, |objects: &mut Objects| {
    objects.stock("networks/leaving", &json!({}));
    objects.stock("networks/leaving/routers/old", &json!({ "peer": ROUTER }));
    objects.stock("networks/leaving/resources/taken", &json!({}));
}, Some(&[EXIT][..]))]
fn a_peer_stays_visible_beside(#[case] plane: ControlPlane, #[case] prepare: fn(&mut Objects), #[case] enabled: Option<&[IpNet]>) -> Outcome {
    plane.opened(async |world| {
        world.shelf.change(prepare);
        let router = world.supplier()?.read(Lookup::Id(ROUTER)).await?.ok_or("the peer is gone")?;
        assert_eq!(router.observed.routes.map(|routes| routes.enabled), enabled.map(|ranges| ranges.iter().copied().collect()));
        Ok(())
    })
}
