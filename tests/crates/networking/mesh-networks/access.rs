use core::{assert_matches, net::IpAddr};
use std::collections::BTreeSet;

use reqwest::{Method, StatusCode};
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_accounts_tests::{Bytes, Objects, Outcome, Request, converges};
use zirbana_mesh_networks::access::{Caller, Connection, Ports, Protocol};

use crate::fixtures::{ControlPlane, NETBIRD, POLICY, ROUTER, TAILSCALE, connection, peer, rule};

// --- [VALUES] --------------------------------------------------------------------------

const OWNER: Uuid = Uuid::from_u128(1);

const COPIES: Protocol = Protocol::Udp(Ports::new(10_000, 32_767).unwrap());

// --- [FIXTURES] ------------------------------------------------------------------------

fn database() -> Connection { connection("n1", "n2", Protocol::Tcp(5432.into())) }

fn every_kind() -> Vec<Connection> {
    let at = |address: [u8; 4]| Connection { from: Caller::At(address.into()), ..connection("n1", "n2", Protocol::Tcp(8080.into())) };
    let protocols = [COPIES, Protocol::Tcp(Ports::ALL), Protocol::Icmp, Protocol::Any].map(|protocol| connection("n1", "n2", protocol));
    let to_itself_and_a_deleted_device = ["n1", "n3"].map(|to| connection("n1", to, Protocol::Any));
    [database(), at([100, 64, 0, 1]), at([100, 64, 0, 9])].into_iter().chain(protocols).chain(to_itself_and_a_deleted_device).collect()
}

fn granted(objects: &mut Objects, grant: &Value) {
    let policy = json!({
        "groups": { "group:ops": ["ops@example.com"] }, "hosts": { "database": "100.64.0.2" },
        "ipsets": { "ipset:office": ["add 100.64.0.0/24", "remove host:database"] }, "grants": [grant],
    });
    objects.edit("tailnet/shop/devices/n2", &json!({ "tags": null }));
    objects.edit("tailnet/shop/acl", &json!({ "text": policy.to_string() }));
}

fn permitted(objects: &mut Objects, stated: &Value) { objects.stock("policies/default", &json!({ "rules": [rule(stated)] })); }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::of_every_kind(vec![], every_kind())]
#[case::beside_one_that_goes(vec![database(), connection("n2", "n1", COPIES)], vec![database()])]
#[case::until_the_last_one_goes(vec![database()], vec![])]
fn a_declared_connection_is_open_and_no_other_one(#[values(TAILSCALE, NETBIRD)] plane: ControlPlane, #[case] former: Vec<Connection>, #[case] next: Vec<Connection>) -> Outcome {
    plane.opened(async |world| {
        let [former, next, theirs] = [former, next, vec![connection("n2", "n1", Protocol::Tcp(9090.into()))]].map(BTreeSet::from_iter);
        let stage = async || -> Outcome {
            world.mesh.reconcile(Uuid::from_u128(2), &theirs).await?;
            world.mesh.reconcile(OWNER, &former).await?;
            Ok(())
        };
        let run = async |(): &()| -> Outcome { Ok(world.mesh.reconcile(OWNER, &next).await.map(drop)?) };
        converges(world.internet, stage, run, async |(): &()| Ok(world.openings())).await?;

        let (listed, unlisted) = next.iter().cloned().partition::<BTreeSet<_>, _>(|open| open.to.id != "n3");
        let caller = |from: &Caller| match from {
            Caller::Member(member) => Some(member.id.clone()),
            Caller::At(address) => (*address == IpAddr::from([100, 64, 0, 1])).then(|| ROUTER.to_owned()),
        };
        let opened = listed.iter().filter_map(|open| Some((caller(&open.from)?, open))).filter(|(from, open)| *from != open.to.id);
        assert_eq!(world.openings(), opened.map(|(from, open)| connection(&from, &open.to.id, open.protocol)).chain(theirs).collect::<BTreeSet<_>>());

        world.shelf.change(|objects| objects.hide("settings", StatusCode::FORBIDDEN));
        let rules = world.mesh.compare(OWNER, &next).await?;
        assert_eq!((rules.missing, rules.unlisted, rules.obsolete), (BTreeSet::new(), unlisted, BTreeSet::new()), "an unchanged tailnet is asked for no settings");
        assert_eq!(rules.wider.len(), usize::from(!next.is_empty()), "the default rule still admits everything");
        let is_kept = world.shelf.change(|objects| match objects.get("tailnet/shop/acl").and_then(|policy| policy["text"].as_str()) {
            Some(policy) => ["// for the night shift", "group:ops"].iter().all(|rule| policy.contains(rule)),
            None => objects.get("policies/default").is_some(),
        });
        assert!(is_kept, "a rule of the team is gone");
        Ok(())
    })
}

#[rstest]
#[case::a_set_that_holds_the_address_of_another_device(TAILSCALE, |objects: &mut Objects| {
    let text = objects.get("tailnet/shop/acl").and_then(|policy| policy["text"].as_str()).map(|text| text.replace("100.64.0.2", "100.64.0.9"));
    objects.edit("tailnet/shop/acl", &json!({ "text": text }));
})]
#[case::a_policy_that_is_switched_off(NETBIRD, |objects: &mut Objects| drop(objects.edit("policies/1", &json!({ "enabled": false })).cloned()))]
fn a_connection_is_opened_again_after_somebody_left(#[case] plane: ControlPlane, #[case] by_hand: fn(&mut Objects)) -> Outcome {
    plane.opened(async |world| {
        let declared = BTreeSet::from([database()]);
        world.mesh.reconcile(OWNER, &declared).await?;
        world.shelf.change(by_hand);
        assert_eq!(world.mesh.compare(OWNER, &declared).await?.missing, declared, "what is left opens nothing");
        world.mesh.reconcile(OWNER, &declared).await?;
        assert_eq!(world.openings(), declared);
        Ok(())
    })
}

#[test]
fn an_edit_of_the_policy_file_during_a_change_survives_it() -> Outcome {
    let rival = |request: &Request<Bytes>| {
        let is_write = *request.method() == Method::POST && request.uri().path().ends_with("/acl");
        is_write.then(|| Request::post(request.uri().clone()).body(Bytes::from(POLICY.replace("tcp:22", "tcp:2222"))).ok()).flatten()
    };
    ControlPlane { rival, ..TAILSCALE }.opened(async |world| {
        let declared = BTreeSet::from([database()]);
        world.mesh.reconcile(OWNER, &declared).await?;
        assert_eq!(world.openings(), declared);
        assert!(world.shelf.change(|objects| objects.get("tailnet/shop/acl").is_some_and(|policy| policy.to_string().contains("tcp:2222"))), "the edit is lost");
        Ok(())
    })
}

#[test]
fn a_policy_file_kept_in_git_is_left_alone_and_gets_its_additions_printed() -> Outcome {
    TAILSCALE.opened(async |world| {
        let declared = BTreeSet::from([database()]);
        world.shelf.change(|objects| objects.publish("settings", &json!({ "aclsExternallyManagedOn": true, "aclsExternalLink": "https://git.example.com/policy" })));
        let rules = world.mesh.reconcile(OWNER, &declared).await?;
        let external = rules.external.ok_or("the file counts as editable")?;
        assert_eq!((&rules.missing, external.link.as_deref(), world.internet.written()), (&declared, Some("https://git.example.com/policy"), 0));
        world.shelf.change(|objects| objects.edit("tailnet/shop/acl", &json!({ "text": external.additions })).is_some());
        assert_eq!(world.openings(), declared, "what is printed opens the connection");
        Ok(())
    })
}

#[test]
fn a_rule_that_fails_a_test_of_the_policy_file_is_not_written() -> Outcome {
    TAILSCALE.opened(async |world| {
        let findings = json!({ "message": "test(s) failed", "data": [{ "user": "tag:shop", "errors": ["address \"100.64.0.2:5432\": want: Drop, got: Accept"] }] });
        world.shelf.change(|objects| objects.publish("validate", &findings));
        assert_matches!(world.mesh.reconcile(OWNER, &[database()].into()).await, Err(ProviderError::Sdk { .. }), "the file states what stays closed");
        assert_eq!(world.internet.written(), 0, "the control plane received no policy file");
        Ok(())
    })
}

#[rstest]
#[case::declared_port(TAILSCALE, granted, json!({ "src": ["tag:shop"], "dst": ["database"], "ip": ["tcp:5432"] }), false)]
#[case::range_around_the_port(TAILSCALE, granted, json!({ "src": ["tag:shop"], "dst": ["database"], "ip": ["5000-6000"] }), true)]
#[case::range_that_two_connections_cover_together(TAILSCALE, granted, json!({ "src": ["tag:shop"], "dst": ["database"], "ip": ["tcp:5432-5434"] }), false)]
#[case::other_protocol(TAILSCALE, granted, json!({ "src": ["tag:shop"], "dst": ["database"], "ip": ["udp:5432"] }), true)]
#[case::ping(TAILSCALE, granted, json!({ "src": ["tag:shop"], "dst": ["database"], "ip": ["icmp:*"] }), false)]
#[case::network_and_address(TAILSCALE, granted, json!({ "src": ["100.64.0.0/10"], "dst": ["100.64.0.2"], "ip": ["*"] }), true)]
#[case::devices_of_a_user(TAILSCALE, granted, json!({ "src": ["autogroup:tagged"], "dst": ["ops@example.com"], "ip": ["*"] }), true)]
#[case::way_back_from_a_group(TAILSCALE, granted, json!({ "src": ["group:ops"], "dst": ["tag:shop"], "ip": ["*"] }), true)]
#[case::address_that_a_set_leaves_out(TAILSCALE, granted, json!({ "src": ["tag:shop"], "dst": ["ipset:office"], "ip": ["*"] }), false)]
#[case::internet(TAILSCALE, granted, json!({ "src": ["*"], "dst": ["autogroup:internet"], "ip": ["*"] }), false)]
#[case::declared_port_of_a_peer(NETBIRD, permitted, json!({ "protocol": "tcp", "ports": ["5432"], "sourceResource": peer("n1"), "destinationResource": peer("n2") }), false)]
#[case::way_back_within_a_group(NETBIRD, permitted, json!({ "protocol": "tcp", "ports": ["5432"], "sources": [{ "id": "servers" }], "destinations": [{ "id": "servers" }] }), true)]
#[case::range_to_a_group(NETBIRD, permitted, json!({ "protocol": "tcp", "port_ranges": [{ "start": 5000, "end": 6000 }], "sourceResource": peer("n1"), "destinations": [{ "id": "servers" }] }), true)]
#[case::every_port_of_a_protocol(NETBIRD, permitted, json!({ "protocol": "udp", "ports": null, "sources": [{ "id": "servers" }], "destinationResource": peer("n2") }), true)]
#[case::other_group(NETBIRD, permitted, json!({ "protocol": "all", "sources": [{ "id": "desks" }], "destinations": [{ "id": "servers" }] }), false)]
fn a_rule_of_the_team_is_named_when_it_opens_more_than_declared(#[case] plane: ControlPlane, #[case] place: fn(&mut Objects, &Value), #[case] rule: Value, #[case] is_wider: bool) -> Outcome {
    plane.opened(async |world| {
        world.shelf.change(|objects| place(objects, &rule));
        let beside = connection("n1", "n2", Protocol::Tcp(Ports::new(5433, 5434).ok_or("no range")?));
        let rules = world.mesh.compare(OWNER, &[database(), beside].into()).await?;
        assert_eq!(!rules.wider.is_empty(), is_wider, "{:?}", rules.wider);
        Ok(())
    })
}
