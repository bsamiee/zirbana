use core::net::{IpAddr, Ipv4Addr};
use core::{assert_matches, ops::RangeInclusive};
use std::collections::BTreeSet;

use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Identity, ProviderError};
use zirbana_accounts_tests::{Internet, Outcome, online};
use zirbana_mesh_networks::Mesh;
use zirbana_mesh_networks::access::{Caller, Connection, Protocol, Rules};

use crate::netbird::{self, ManagementApi};
use crate::tailscale::{ControlPlane, POLICY, State, device, tailnet};

// --- [FIXTURES] ------------------------------------------------------------------------

const COPIES: RangeInclusive<u16> = 10000..=32767;

fn mesh() -> Result<Mesh, ProviderError> { Ok(tailnet()?.into()) }

fn member(id: &str) -> Identity { Identity { id: id.to_owned(), immutable: id.to_owned() } }

fn called(from: impl Into<Caller>, to: &str, ports: RangeInclusive<u16>) -> Connection<Caller> {
    let (first_port, last_port) = ports.into_inner();
    Connection { from: from.into(), to: member(to), protocol: Protocol::Tcp, first_port, last_port }
}

fn connection(from: &str, to: &str, ports: RangeInclusive<u16>) -> Connection<Caller> { called(member(from), to, ports) }

fn missing(rules: &Rules) -> Vec<String> { rules.missing.iter().map(ToString::to_string).collect() }

async fn with_a_deleted_and_an_unknown_device(internet: &Internet, network: &Mesh, [caller, unknown]: [Ipv4Addr; 2]) -> Outcome {
    let (owner, database) = (Uuid::new_v4(), 5432..=5432);
    let [by_address, unlisted] = [caller, unknown].map(|address| called(IpAddr::from(address), "n2", database.clone()));
    let declared = BTreeSet::from([by_address, unlisted, connection("n1", "n3", database.clone())]);
    assert_eq!((missing(&network.reconcile(owner, &declared).await?), internet.written()), (vec!["n1 to n3 on tcp:5432".to_owned()], 1), "the rule without the deleted device is written");
    assert_eq!((missing(&network.reconcile(owner, &declared).await?), internet.written()), (vec!["n1 to n3 on tcp:5432".to_owned()], 0), "and written once");
    assert_eq!(missing(&network.compare(owner, &BTreeSet::from([connection("n1", "n2", database)])).await?), Vec::<String>::new(), "an address names its device");
    Ok(())
}

fn with_policy_file(prepare: impl FnOnce(&mut State), test: impl AsyncFnOnce(&Internet, &ControlPlane) -> Outcome) -> Outcome {
    let site = ControlPlane { devices: vec![device("n1", "100.64.0.1"), device("n2", "100.64.0.2")], is_near: true, ..ControlPlane::default() };
    online(site.clone(), async |internet| {
        prepare(&mut site.state.lock());
        test(internet, &site).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn rules_of_an_owner_come_and_go_beside_those_of_others_in_a_policy_file() -> Outcome {
    let test = async |internet: &Internet, site: &ControlPlane| {
        let (network, owner, other) = (mesh()?, Uuid::new_v4(), Uuid::new_v4());
        let [database, metrics] = [connection("n1", "n2", 5432..=5432), connection("n2", "n1", 9090..=9090)].map(|connection| BTreeSet::from([connection]));
        network.reconcile(other, &metrics).await?;
        let rules = network.reconcile(owner, &database).await?;
        assert_eq!(rules.wider, BTreeSet::from(["* to *:*".to_owned()]), "the default rule still admits everything");
        internet.written();
        assert!(network.reconcile(owner, &database).await?.missing.is_empty());
        assert_eq!(internet.written(), 0, "an unchanged set of rules is written once");
        network.reconcile(owner, &BTreeSet::new()).await?;
        let policy = site.state.lock().policy.clone();
        assert!(!policy.contains(&owner.simple().to_string()), "rules nobody declares stay: {policy}");
        assert!(policy.contains("// for the night shift") && policy.contains("group:ops"), "rules of the team are gone: {policy}");
        assert!(network.compare(other, &metrics).await?.missing.is_empty(), "rules of another owner are gone: {policy}");
        Ok(())
    };
    with_policy_file(|_| (), test)
}

#[test]
fn an_edit_of_the_policy_file_during_a_change_survives_it() -> Outcome {
    let edited = POLICY.replace("tcp:22", "tcp:2222");
    let test = async |_: &Internet, site: &ControlPlane| {
        let (network, owner, connections) = (mesh()?, Uuid::new_v4(), BTreeSet::from([connection("n1", "n2", 5432..=5432)]));
        network.reconcile(owner, &connections).await?;
        assert!(site.state.lock().policy.contains("tcp:2222"), "the edit is lost");
        assert!(network.compare(owner, &connections).await?.missing.is_empty(), "the declared rule is missing");
        Ok(())
    };
    with_policy_file(|state| state.edit_after_read = Some(edited), test)
}

#[test]
fn a_policy_file_kept_in_git_is_left_alone_and_gets_its_additions_printed() -> Outcome {
    let test = async |internet: &Internet, _: &ControlPlane| {
        let connections = BTreeSet::from([connection("n1", "n2", 5432..=5432)]);
        let rules = mesh()?.reconcile(Uuid::new_v4(), &connections).await?;
        let external = rules.external.as_ref().ok_or("the file counts as editable")?;
        assert_eq!((missing(&rules), internet.written()), (vec!["n1 to n2 on tcp:5432".to_owned()], 0));
        assert_eq!(external.link.as_deref(), Some("https://git.example.com/policy"));
        assert!(external.additions.contains("tcp:5432") && external.additions.contains("100.64.0.2"), "{}", external.additions);
        Ok(())
    };
    with_policy_file(|state| state.is_external = true, test)
}

#[test]
fn a_deleted_device_keeps_no_other_one_from_its_rule_in_a_policy_file() -> Outcome {
    let addresses = [Ipv4Addr::new(100, 64, 0, 1), Ipv4Addr::new(100, 64, 0, 9)];
    with_policy_file(|_| (), async |internet: &Internet, _: &ControlPlane| with_a_deleted_and_an_unknown_device(internet, &mesh()?, addresses).await)
}

#[test]
fn a_deleted_device_keeps_no_other_one_from_its_rule_at_netbird() -> Outcome {
    let site = ManagementApi { is_near: true, ..ManagementApi::default() };
    online(site.clone(), async |internet| {
        site.state.lock().objects.insert("peers/n2".to_owned(), netbird::peer("web", "10.64.0.2", &json!([])));
        with_a_deleted_and_an_unknown_device(internet, &Mesh::from(netbird::client()?), [Ipv4Addr::new(10, 64, 0, 1), Ipv4Addr::new(10, 64, 0, 9)]).await
    })
}

#[test]
fn a_rule_that_fails_a_test_of_the_policy_file_is_not_written() -> Outcome {
    let test = async |internet: &Internet, _: &ControlPlane| {
        let connections = BTreeSet::from([connection("n1", "n2", 5432..=5432)]);
        assert_matches!(mesh()?.reconcile(Uuid::new_v4(), &connections).await, Err(ProviderError::Sdk { .. }), "the file states what stays closed");
        assert_eq!(internet.written(), 0, "the control plane received no policy file");
        Ok(())
    };
    let findings = json!({ "message": "test(s) failed", "data": [{ "user": "tag:shop", "errors": ["address \"100.64.0.2:5432\": want: Drop, got: Accept"] }] });
    with_policy_file(|state| state.findings = Some(findings), test)
}

#[rstest]
#[case::port_that_is_declared(json!({ "src": ["tag:shop"], "dst": ["database"], "ip": ["tcp:5432"] }), false)]
#[case::other_port(json!({ "src": ["tag:shop"], "dst": ["database"], "ip": ["tcp:22"] }), true)]
#[case::range_around_the_port(json!({ "src": ["tag:shop"], "dst": ["database"], "ip": ["5000-6000"] }), true)]
#[case::other_protocol(json!({ "src": ["tag:shop"], "dst": ["database"], "ip": ["udp:5432"] }), true)]
#[case::ping(json!({ "src": ["tag:shop"], "dst": ["database"], "ip": ["icmp:*"] }), false)]
#[case::network_and_address(json!({ "src": ["100.64.0.0/10"], "dst": ["100.64.0.2"], "ip": ["*"] }), true)]
#[case::devices_of_a_user(json!({ "src": ["autogroup:tagged"], "dst": ["ops@example.com"], "ip": ["*"] }), true)]
#[case::way_back_from_a_group(json!({ "src": ["group:ops"], "dst": ["tag:shop"], "ip": ["*"] }), true)]
#[case::address_that_a_set_leaves_out(json!({ "src": ["tag:shop"], "dst": ["ipset:office"], "ip": ["*"] }), false)]
#[case::internet(json!({ "src": ["*"], "dst": ["autogroup:internet"], "ip": ["*"] }), false)]
fn a_grant_of_the_team_that_opens_more_than_declared_is_named(#[case] grant: Value, #[case] is_wider: bool) -> Outcome {
    let policy = json!({
        "groups": { "group:ops": ["ops@example.com"] }, "hosts": { "database": "100.64.0.2" },
        "ipsets": { "ipset:office": ["add 100.64.0.0/24", "remove host:database"] }, "grants": [grant],
    });
    let prepare = |state: &mut State| {
        state.policy = policy.to_string();
        let laptop = state.devices.iter_mut().filter(|device| device.get("nodeId") == Some(&json!("n2")));
        laptop.for_each(|device| (device["tags"], device["user"]) = (Value::Null, json!("ops@example.com")));
    };
    let test = async |_: &Internet, _: &ControlPlane| {
        let rules = mesh()?.compare(Uuid::new_v4(), &BTreeSet::from([connection("n1", "n2", 5432..=5432)])).await?;
        assert_eq!(!rules.wider.is_empty(), is_wider, "{:?}", rules.wider);
        Ok(())
    };
    with_policy_file(prepare, test)
}

#[rstest]
#[case::port_that_is_declared(json!({ "protocol": "tcp", "ports": ["5432"], "sourceResource": { "type": "peer", "id": "n1" }, "destinationResource": { "type": "peer", "id": "n2" } }), false)]
#[case::way_back(json!({ "protocol": "tcp", "ports": ["5432"], "sources": [{ "id": "servers" }], "destinations": [{ "id": "servers" }] }), true)]
#[case::range(json!({ "protocol": "tcp", "port_ranges": [{ "start": 5000, "end": 6000 }], "sourceResource": { "type": "peer", "id": "n1" }, "destinations": [{ "id": "servers" }] }), true)]
#[case::every_port_of_a_protocol(json!({ "protocol": "udp", "ports": null, "sources": [{ "id": "servers" }], "destinationResource": { "type": "peer", "id": "n2" } }), true)]
#[case::ping(json!({ "protocol": "icmp", "sources": [{ "id": "servers" }], "destinations": [{ "id": "servers" }] }), false)]
#[case::other_group(json!({ "protocol": "all", "sources": [{ "id": "desks" }], "destinations": [{ "id": "servers" }] }), false)]
fn a_policy_of_the_team_that_opens_more_than_declared_is_named(#[case] rule: Value, #[case] is_wider: bool) -> Outcome {
    let site = ManagementApi { is_near: true, ..ManagementApi::default() };
    online(site.clone(), async |_| {
        let common = json!({ "name": "team", "enabled": true, "action": "accept", "bidirectional": false });
        let rule = [&common, &rule].into_iter().filter_map(Value::as_object).flatten().map(|(field, value)| (field.clone(), value.clone())).collect::<Value>();
        let policy = json!({ "name": "team", "enabled": true, "rules": [rule] });
        let second = netbird::peer("web", "10.64.0.2", &json!([{ "id": "servers", "name": "servers" }]));
        site.state.lock().objects.extend([("peers/n2".to_owned(), second), ("policies/default".to_owned(), policy)]);
        let rules = Mesh::from(netbird::client()?).compare(Uuid::new_v4(), &BTreeSet::from([connection("n1", "n2", 5432..=5432)])).await?;
        assert_eq!(!rules.wider.is_empty(), is_wider, "{:?}", rules.wider);
        Ok(())
    })
}

#[test]
fn a_range_of_ports_is_one_grant_that_covers_the_ports_in_it() -> Outcome {
    let inside = json!({ "src": ["tag:shop"], "dst": ["tag:shop"], "ip": ["tcp:12000", "tcp:20000-20010"] });
    let test = async |_: &Internet, site: &ControlPlane| {
        let (network, owner) = (mesh()?, Uuid::new_v4());
        let connections = BTreeSet::from([connection("n1", "n2", COPIES), connection("n2", "n1", COPIES)]);
        let rules = network.reconcile(owner, &connections).await?;
        assert_eq!(rules.wider, BTreeSet::new(), "the grant of the team opens nothing beyond the range");
        assert!(site.state.lock().policy.contains("tcp:10000-32767"), "the range stands in one entry");
        assert!(network.compare(owner, &connections).await?.missing.is_empty(), "the range is read back as it was written");
        Ok(())
    };
    with_policy_file(|state| state.policy = json!({ "grants": [inside] }).to_string(), test)
}

#[test]
fn a_range_of_ports_is_one_policy_at_netbird() -> Outcome {
    let site = ManagementApi { is_near: true, ..ManagementApi::default() };
    online(site.clone(), async |internet| {
        site.state.lock().objects.insert("peers/n2".to_owned(), netbird::peer("web", "10.64.0.2", &json!([{ "id": "servers", "name": "servers" }])));
        let (network, owner, connections) = (Mesh::from(netbird::client()?), Uuid::new_v4(), BTreeSet::from([connection("n1", "n2", COPIES)]));
        network.reconcile(owner, &connections).await?;
        let ranges = site.state.lock().objects.values().filter_map(|object| object.pointer("/rules/0/port_ranges").cloned()).collect::<Vec<_>>();
        assert_eq!(ranges, [json!([{ "start": 10000, "end": 32767 }])]);
        internet.written();
        assert!(network.reconcile(owner, &connections).await?.missing.is_empty());
        assert_eq!(internet.written(), 0, "an unchanged range is written once");
        Ok(())
    })
}

#[test]
fn netbird_gets_one_policy_per_connection_and_keeps_those_of_others() -> Outcome {
    let site = ManagementApi { is_near: true, ..ManagementApi::default() };
    online(site.clone(), async |internet| {
        site.state.lock().objects.insert("peers/n2".to_owned(), netbird::peer("web", "10.64.0.2", &json!([{ "id": "servers", "name": "servers" }])));
        let (network, owner) = (Mesh::from(netbird::client()?), Uuid::new_v4());
        let policies = || site.state.lock().objects.keys().filter(|path| path.starts_with("policies/")).count();
        let connections = BTreeSet::from([connection("n1", "n2", 5432..=5432), connection("n2", "n1", 9090..=9090)]);
        let rules = network.reconcile(owner, &connections).await?;
        assert_eq!((policies(), rules.wider), (3, BTreeSet::from(["Default".to_owned()])));
        internet.written();
        assert!(network.reconcile(owner, &connections).await?.missing.is_empty());
        assert_eq!(internet.written(), 0, "an unchanged policy is written once");
        network.reconcile(owner, &BTreeSet::from([connection("n1", "n2", 5432..=5432)])).await?;
        assert_eq!((policies(), internet.written()), (2, 1), "one policy goes with its connection");
        Ok(())
    })
}
