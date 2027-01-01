use core::iter;
use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::FutureExt;
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::Method;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::google::compute_engine;
use zirbana_accounts_tests::{Cloud, Objects, Outcome, Shelf, bought, keeps_the_contract, online};
use zirbana_virtual_networks::resources::{Ipv6Access, NatGateway, NatGatewayRequest, Network, Peering, PeeringRequest, Subnet, SubnetRequest};
use zirbana_virtual_networks::topology::{NetworkSpec, Part, SubnetSpec, Topology};

use super::fixtures::{
    AZURE, Account, DIGITALOCEAN, GOOGLE, GOOGLE_MACHINES, MACHINE_NUMBER, MACHINE_OWNER, MICROSOFT_NETWORK, WITHIN, each_subnet, key, opening, outward, routed, rule, spec, with_subnet,
};

// --- [VALUES] --------------------------------------------------------------------------

const DENIED: [(&str, &[&str]); 2] = [("22", &["0.0.0.0/1", "128.0.0.0/1"]), ("443", &["198.51.100.9/32"])];
const EVERYWHERE: &[&str] = &["0.0.0.0/0"];

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DECLARATIONS]

fn admitting(shop: &NetworkSpec, rules: [&[(u16, &str)]; 2]) -> Outcome<[Option<NetworkSpec>; 2]> {
    let [former, next] = rules.map(|rules| Outcome::Ok(opening(shop, &rules.iter().map(|&(port, source)| rule(port, source)).collect::<Outcome<Vec<_>>>()?)));
    Ok([Some(former?), Some(next?)])
}

fn moved(shop: &NetworkSpec) -> Outcome<NetworkSpec> {
    let mut left = shop.clone();
    let subnet = left.subnets.remove(&"10.20.2.0/24".parse::<IpNet>()?).ok_or("the shop has no such subnet")?;
    with_subnet(&left, "10.20.2.0/23", subnet)
}

fn numbered(shop: NetworkSpec, access: Ipv6Access) -> NetworkSpec { NetworkSpec { ipv6: true, ..each_subnet(shop, |subnet| SubnetSpec { ipv6: Some(access), ..subnet }) } }

// --- [MACHINES_BY_HAND]

fn launched(objects: &Objects, subnets: &str) -> [(&'static str, String, &'static str); 2] {
    [("router", "10.20.1.0/24", "10.20.1.9"), ("web", "10.20.2.0/24", "10.20.2.9")].map(|(machine, range, address)| {
        let subnet = objects.rows(subnets).find(|(_, subnet)| subnet.to_string().contains(range)).map_or_default(|(place, _)| place.clone());
        (machine, subnet, address)
    })
}

fn launch_at_azure(objects: &mut Objects, network: &str) {
    for (machine, subnet, address) in launched(objects, &format!("{network}/subnets")) {
        let card = format!("{MICROSOFT_NETWORK}/networkinterfaces/{machine}");
        let configured = json!([{ "properties": { "subnet": { "id": format!("/{subnet}") }, "privateIPAddress": address } }]);
        objects.stock(&card, &json!({ "location": "westus", "properties": { "resourceGuid": machine, "ipConfigurations": configured } }));
        let held = json!({ "vmId": MACHINE_NUMBER, "networkProfile": { "networkInterfaces": [{ "id": format!("/{card}") }] } });
        objects.stock(&format!("subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/virtualmachines/{machine}"), &json!({ "location": "westus", "properties": held }));
    }
}

fn launch_at_google(objects: &mut Objects, network: &str, owner: Uuid) {
    for (machine, subnet, address) in launched(objects, "compute/v1/projects/prod/regions/europe-west1/subnetworks") {
        let interface = json!({ "subnetwork": format!("https://www.googleapis.com/{subnet}"), "network": network, "networkIP": address });
        let labels = compute_engine::marks(owner).into_iter().collect::<Value>();
        objects.stock(&format!("{GOOGLE_MACHINES}/{machine}"), &json!({ "id": MACHINE_NUMBER, "status": "RUNNING", "labels": labels, "networkInterfaces": [interface] }));
    }
}

// --- [RULES_BY_HAND]

fn edit_subnets(objects: &mut Objects, network: &str, stated: &Value) {
    let subnets = objects.rows(&format!("{network}/subnets")).map(|(place, _)| place.clone()).collect_vec();
    for subnet in subnets {
        objects.edit(&subnet, &json!({ "properties": stated }));
    }
}

fn state_at_azure(objects: &mut Objects, access: &str, first: u64, stated: &[(&str, &[&str])]) {
    let added = (first..).zip(stated).map(|(priority, (port, sources))| {
        json!({ "name": format!("by-hand-{port}"), "properties": {
            "priority": priority, "direction": "Inbound", "access": access, "protocol": "Tcp", "sourceAddressPrefixes": sources, "sourcePortRange": "*",
            "destinationAddressPrefix": "*", "destinationPortRange": port
        } })
    });
    let added = added.collect_vec();
    let groups = objects.rows(&format!("{MICROSOFT_NETWORK}/networksecuritygroups")).map(|(place, group)| (place.clone(), group.pointer("/properties/securityRules").cloned())).collect_vec();
    for (place, mut rules) in groups {
        let priorities = rules.iter_mut().filter_map(Value::as_array_mut).flatten().filter_map(|rule| rule.pointer_mut("/properties/priority"));
        priorities.filter(|priority| priority.as_u64() >= Some(first)).for_each(|priority| *priority = json!(priority.as_u64().map(|held| held + 100)));
        let rules = iter::chain(rules.iter().filter_map(Value::as_array).flatten(), &added).collect_vec();
        objects.edit(&place, &json!({ "etag": "by-hand", "properties": { "securityRules": rules } }));
    }
}

fn state_at_digitalocean(objects: &mut Objects, name: &str, (field, target): (&str, &Value), rules: &[(&str, &str, &str, &[&str])]) {
    let rules = rules.iter().map(|(action, protocol, ports, sources)| json!({ "action": action, "protocol": protocol, "ports": ports, "sources": { "addresses": sources } }));
    objects.stock(&format!("firewalls/{name}"), &json!({ "name": name, (field): target, "inbound_rules": rules.collect_vec() }));
}

fn deny_at_google(objects: &mut Objects, network: &str) {
    for (port, sources) in DENIED {
        let denied = json!([{ "IPProtocol": "tcp", "ports": [port] }]);
        let native = json!({ "id": port, "network": network, "priority": 100, "sourceRanges": sources, "denied": denied });
        objects.stock(&format!("compute/v1/projects/prod/global/firewalls/by-hand-{port}"), &native);
    }
}

fn governed(order: &str) -> Shelf {
    let rule = |priority: u32, action: &str, port: &str, source: &str| {
        let traffic = json!({ "srcIpRanges": [source], "layer4Configs": [{ "ipProtocol": "tcp", "ports": [port] }] });
        json!({ "priority": priority, "action": action, "direction": "INGRESS", "match": traffic })
    };
    let passed = rule(1, "goto_next", "443", "0.0.0.0/0");
    let baseline = [passed, rule(2, "deny", "443", "0.0.0.0/0"), rule(3, "deny", "22", "0.0.0.0/0"), rule(4, "allow", "9100", "198.51.100.0/24")];
    let team = [rule(1, "deny", "9100", "0.0.0.0/0"), rule(2, "deny", "8443", "0.0.0.0/0")];
    let policies = json!([
        { "type": "NETWORK_REGIONAL", "name": "edge", "rules": [rule(1, "deny", "5432", "0.0.0.0/0")] },
        { "type": "NETWORK", "name": "team", "rules": team },
        { "type": "HIERARCHY", "displayName": "baseline", "rules": baseline }
    ]);
    let enforcement = json!({ "networkFirewallPolicyEnforcementOrder": order });
    Shelf::google(move |objects| {
        objects.publish("getEffectiveFirewalls", &json!({ "firewallPolicys": policies }));
        objects.publish("networks", &enforcement);
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTRACT]

#[rstest]
#[case::azure(AZURE, &[])]
#[case::digitalocean(DIGITALOCEAN, &[])]
#[case::google(GOOGLE, &[Ipv4Addr::new(203, 0, 113, 9)])]
fn a_supplier_keeps_the_contract(#[case] account: Account, #[case] addresses: &[Ipv4Addr]) -> Outcome {
    online((account.shelf)(), async |internet| {
        let (account, prefix) = ((account.networks)()?, "10.20.1.0/24".parse::<IpNet>()?);
        let networks = &*account;
        let network = async |range: &str| bought::<Network>(networks, &spec(range, &[])?, Uuid::new_v4()).await;
        keeps_the_contract::<Network, _>(internet, networks, async || spec("10.20.0.0/16", &[]), |spec| spec).await?;
        keeps_the_contract::<Subnet, _>(internet, networks, async || network("10.20.0.0/16").await, |held| SubnetRequest { network: &held.identity.id, prefix, .. }).await?;
        let ends = async || Ok((network("10.20.0.0/16").await?, network("10.30.0.0/16").await?));
        keeps_the_contract::<Peering, _>(internet, networks, ends, |(near, far)| PeeringRequest { network: &near.identity.id, remote: &far.identity.id, peer: &far.observed, accepts: false }).await?;
        let place = async || {
            let network = network("10.20.0.0/16").await?;
            let subnet = bought::<Subnet>(networks, SubnetRequest { network: &network.identity.id, prefix, .. }, Uuid::new_v4()).await?;
            Ok((network, subnet, addresses.iter().copied().collect::<BTreeSet<_>>()))
        };
        let size = outward(networks).size;
        keeps_the_contract::<NatGateway, _>(internet, networks, place, |(network, subnet, addresses)| NatGatewayRequest {
            network: &network.identity.id,
            subnet: &subnet.identity.id,
            size,
            addresses,
            ..
        })
        .await
    })
}

// --- [CHANGES]

#[rstest]
#[case::as_they_arrive(|shop: NetworkSpec| Ok([None, Some(shop)]))]
#[case::as_they_leave(|shop: NetworkSpec| Ok([Some(shop), None]))]
#[case::as_a_port_opens(|shop: NetworkSpec| admitting(&shop, [&[(22, "203.0.113.7/32")], &[(22, "203.0.113.7/32"), (443, "0.0.0.0/0")]]))]
#[case::as_ports_narrow(|shop: NetworkSpec| admitting(&shop, [&[(22, "203.0.113.0/24"), (443, "0.0.0.0/0")], &[(22, "203.0.113.7/32")]]))]
#[case::as_a_firewall_arrives(|shop: NetworkSpec| Ok([Some(NetworkSpec { ingress: None, ..shop.clone() }), Some(shop)]))]
#[case::as_ingress_is_withdrawn(|shop: NetworkSpec| Ok([Some(shop.clone()), Some(NetworkSpec { ingress: None, ..shop })]))]
#[case::as_a_gateway_leaves(|shop: NetworkSpec| Ok([Some(shop.clone()), Some(each_subnet(shop, |subnet| SubnetSpec { nat: None, ..subnet }))]))]
#[case::as_a_subnet_moves(|shop: NetworkSpec| Ok([Some(shop.clone()), Some(moved(&shop)?)]))]
fn networks_end_as_declared_under_another_name_after_a_cut_at_any_write(
    #[values(AZURE, DIGITALOCEAN, GOOGLE)] account: Account,
    #[case] states: fn(NetworkSpec) -> Outcome<[Option<NetworkSpec>; 2]>,
) -> Outcome {
    account.opened(async |world| world.reaches(states(world.shop()?)?, |_, _| ()).await)
}

#[rstest]
#[case::with_a_rule_that_stays_before_a_denial(
    AZURE,
    |shop: NetworkSpec| admitting(&shop, [&[(22, "203.0.113.7/32")], &[(22, "203.0.113.7/32"), (443, "0.0.0.0/0"), (8000, "0.0.0.0/0"), (8080, "0.0.0.0/0")]]),
    |objects: &mut Objects, _: &str| state_at_azure(objects, "Deny", 101, &[("22", EVERYWHERE)])
)]
#[case::with_subnets_that_lost_their_group(
    AZURE,
    |shop: NetworkSpec| admitting(&shop, [&[], &[(22, "203.0.113.7/32"), (443, "0.0.0.0/0")]]),
    |objects: &mut Objects, network: &str| {
        edit_subnets(objects, network, &json!({ "networkSecurityGroup": null }));
        state_at_azure(objects, "Allow", 150, &[("22", &["203.0.113.0/24"])]);
        state_at_azure(objects, "Deny", 101, &[("443", EVERYWHERE)]);
    }
)]
#[case::without_ingress_behind_a_denial_of_all_traffic(
    DIGITALOCEAN,
    |shop: NetworkSpec| Ok([Some(shop.clone()), Some(NetworkSpec { ingress: None, ..shop })]),
    |objects: &mut Objects, network: &str| {
        let denied = ["tcp", "udp", "icmp"].map(|protocol| ("deny", protocol, "0", EVERYWHERE));
        state_at_digitalocean(objects, "by-hand", ("tags", &json!([format!("vpc:{network}")])), &denied);
    }
)]
#[case::beside_a_route_to_a_machine_nobody_knows(DIGITALOCEAN, |shop: NetworkSpec| Ok([None, Some(routed(&shop)?)]))]
#[case::as_a_route_through_a_machine_arrives_at_azure(AZURE, |shop: NetworkSpec| Ok([Some(shop.clone()), Some(routed(&shop)?)]), launch_at_azure)]
#[case::as_a_route_through_a_machine_leaves_azure(AZURE, |shop: NetworkSpec| Ok([Some(routed(&shop)?), Some(shop)]), launch_at_azure)]
#[case::as_a_route_through_a_machine_arrives_at_google(
    GOOGLE,
    |shop: NetworkSpec| Ok([Some(shop.clone()), Some(routed(&shop)?)]),
    |objects: &mut Objects, network: &str| launch_at_google(objects, network, MACHINE_OWNER)
)]
#[case::as_a_route_through_a_machine_leaves_google(
    GOOGLE,
    |shop: NetworkSpec| Ok([Some(routed(&shop)?), Some(shop)]),
    |objects: &mut Objects, network: &str| launch_at_google(objects, network, MACHINE_OWNER)
)]
#[case::outside_the_region_of_the_account(GOOGLE, |shop: NetworkSpec| {
    Ok([None, Some(each_subnet(shop, |subnet| SubnetSpec { location: Some("us-central1".to_owned()), ..subnet }))])
})]
#[case::with_ipv6_inside(GOOGLE, |shop: NetworkSpec| Ok([Some(shop.clone()), Some(numbered(shop, Ipv6Access::Internal))]))]
#[case::with_ipv6_for_everybody(GOOGLE, |shop: NetworkSpec| Ok([Some(shop.clone()), Some(numbered(shop, Ipv6Access::External))]))]
fn networks_end_as_declared_where_one_supplier_differs(
    #[case] account: Account,
    #[case] states: fn(NetworkSpec) -> Outcome<[Option<NetworkSpec>; 2]>,
    #[case(default(|_: &mut Objects, _: &str| ()))] by_hand: fn(&mut Objects, &str),
) -> Outcome {
    account.opened(async |world| world.reaches(states(world.shop()?)?, by_hand).await)
}

#[test]
fn a_record_that_still_stands_differs_in_nothing_while_its_declaration_changes() -> Outcome {
    GOOGLE.opened(async |world| {
        let shop = world.shop()?;
        let former = world.declare("shop", Some(shop.clone()))?;
        former.reconcile(None, WITHIN).await?;
        let wider = NetworkSpec { prefixes: BTreeSet::from(["10.20.0.0/15".parse()?]), ipv6: true, ..opening(&shop, &[]) };
        let declared = world.declare("shop", Some(wider))?;
        let observed = declared.observe(declared.keys()).await?;
        let changed = |topology: &Topology| topology.compare([key(Part::Network)], &observed).flat_map(|(.., comparison)| comparison.differences).map(|difference| difference.field).collect_vec();
        let recorded = former.keys().into_iter().filter_map(|key| Some((key.clone(), former.part(&key)?)));
        assert_eq!((changed(&declared), changed(&declared.with_parts(recorded))), (vec!["ipv6".into()], Vec::new()));
        Ok(())
    })
}

#[test]
fn every_droplet_stands_behind_the_firewall_and_a_rule_for_one_opens_nothing_for_all() -> Outcome {
    DIGITALOCEAN.opened(async |world| {
        let shop = world.shop()?;
        let droplets = |objects: &mut Objects, network: &str| {
            for (id, size) in [(8, "s-1vcpu-1gb"), (9, "gpu-h100x1-80gb")] {
                objects.stock(&format!("droplets/{id}"), &json!({ "vpc_uuid": network, "size_slug": size, "tags": [] }));
            }
            state_at_digitalocean(objects, "one", ("droplet_ids", &json!([8])), &[("allow", "tcp", "5432", EVERYWHERE)]);
            state_at_digitalocean(objects, "every", ("tags", &json!([format!("vpc:{network}")])), &[("allow", "tcp", "8080", EVERYWHERE), ("deny", "tcp", "25", EVERYWHERE)]);
        };
        world.reaches([Some(NetworkSpec { ingress: None, ..shop.clone() }), Some(shop.clone())], droplets).await?;
        let found = world.declare("shop", Some(shop))?.observe([key(Part::Firewall)]).await?.remove(&key(Part::Firewall));
        let firewall = found.and_then(|found| found.observed.try_as_firewall()).ok_or("the network has no firewall")?;
        let told = (&firewall.unmanaged, firewall.undecoded.len());
        assert_eq!(told, (&BTreeSet::from([rule(8080, "0.0.0.0/0")?]), 2), "a rule for one Droplet is none of the network, and a denial of one port hides no other: {firewall:?}");
        let is_guarded = |droplet: &Value| droplet["tags"] == json!([format!("vpc:{}", droplet["vpc_uuid"].as_str().unwrap_or_default())]);
        let guarded = world.shelf.change(|objects| objects.rows("droplets").filter(|(_, droplet)| is_guarded(droplet)).count());
        assert_eq!(guarded, 2, "a Droplet and a GPU Droplet of the network stand behind its firewall");
        Ok(())
    })
}

// --- [REFUSALS]

#[rstest]
#[case::the_security_group_of_others(
    AZURE,
    |shop: NetworkSpec| Ok([Some(NetworkSpec { ingress: None, ..shop.clone() }), Some(shop)]),
    &["by-hand"],
    |objects: &mut Objects, network: &str| {
        let group = format!("{MICROSOFT_NETWORK}/networksecuritygroups/by-hand");
        objects.stock(&group, &json!({ "location": "westus" }));
        edit_subnets(objects, network, &json!({ "networkSecurityGroup": { "id": format!("/{group}") } }));
    }
)]
#[case::an_endpoint_in_a_subnet_that_moves(
    AZURE,
    |shop: NetworkSpec| Ok([Some(shop.clone()), Some(moved(&shop)?)]),
    &["by-hand"],
    |objects: &mut Objects, network: &str| edit_subnets(objects, network, &json!({ "privateEndpoints": [{ "id": format!("/{MICROSOFT_NETWORK}/privateendpoints/by-hand") }] }))
)]
#[case::a_machine_and_a_subnet_in_a_network_that_leaves(
    DIGITALOCEAN,
    |shop: NetworkSpec| Ok([Some(shop), None]),
    &["machine 7", "subnet by-hand"],
    |objects: &mut Objects, network: &str| {
        let subnets = format!("vpcs/{network}/subnets");
        let default = objects.rows(&subnets).find(|(_, subnet)| subnet["default"] == true).map_or_default(|(place, _)| place.clone());
        objects.stock(&format!("{default}/members/7"), &json!({ "urn": "do:droplet:7" }));
        objects.stock(&format!("{subnets}/by-hand"), &json!({ "name": "by-hand", "ip_range": "10.20.9.0/24", "region": "fra1" }));
    }
)]
#[case::a_machine_in_a_subnet_that_moves(
    GOOGLE,
    |shop: NetworkSpec| Ok([Some(shop.clone()), Some(moved(&shop)?)]),
    &["machine web"],
    |objects: &mut Objects, network: &str| launch_at_google(objects, network, MACHINE_OWNER)
)]
#[case::a_machine_of_somebody_else(
    GOOGLE,
    |shop: NetworkSpec| Ok([Some(shop.clone()), Some(routed(&shop)?)]),
    &["router"],
    |objects: &mut Objects, network: &str| launch_at_google(objects, network, Uuid::from_u128(22))
)]
#[case::a_policy_that_passes_other_traffic_on(
    Account { shelf: || governed("AFTER_CLASSIC_FIREWALL"), ..GOOGLE },
    |shop: NetworkSpec| admitting(&shop, [&[(443, "0.0.0.0/0"), (5432, "0.0.0.0/0"), (8443, "0.0.0.0/0"), (9100, "198.51.100.4/32")], &[(22, "203.0.113.7/32")]]),
    &["deny by rule 3 of baseline"]
)]
#[case::a_policy_of_the_network(
    Account { shelf: || governed("BEFORE_CLASSIC_FIREWALL"), ..GOOGLE },
    |shop: NetworkSpec| admitting(&shop, [&[], &[(8443, "0.0.0.0/0")]]),
    &["deny by rule 2 of team"]
)]
#[case::a_policy_in_the_region_of_a_subnet(
    Account { shelf: || governed("BEFORE_CLASSIC_FIREWALL"), ..GOOGLE },
    |shop: NetworkSpec| admitting(&shop, [&[], &[(5432, "0.0.0.0/0")]]),
    &["deny by rule 1 of edge"]
)]
#[case::a_policy_before_the_network_has_a_subnet(
    Account { shelf: || governed("AFTER_CLASSIC_FIREWALL"), ..GOOGLE },
    |shop: NetworkSpec| Ok([Some(NetworkSpec { subnets: BTreeMap::new(), ingress: None, ..shop.clone() }), Some(shop)]),
    &["deny by rule 3 of baseline"]
)]
#[case::an_ipv6_range_that_its_supplier_never_takes_back(
    GOOGLE,
    |shop: NetworkSpec| Ok([Some(numbered(shop.clone(), Ipv6Access::Internal)), Some(NetworkSpec { ipv6: true, ..shop })]),
    &["subnet 10.20.1.0/24"]
)]
fn a_run_names_what_is_in_its_way_before_its_first_write(
    #[case] account: Account,
    #[case] states: fn(NetworkSpec) -> Outcome<[Option<NetworkSpec>; 2]>,
    #[case] names: &[&str],
    #[case(default(|_: &mut Objects, _: &str| ()))] by_hand: fn(&mut Objects, &str),
) -> Outcome {
    account.opened(async |world| {
        let [former, next] = states(world.shop()?)?;
        let (former, next) = (world.declare("shop", former)?, world.declare("shop", next)?);
        let network = former.reconcile(None, WITHIN).await?.remove(&key(Part::Network)).ok_or("the shop has no network")?.identity.id;
        world.shelf.change(|objects| by_hand(objects, &network));
        world.refuses(&next, Some(&former), names).await
    })
}

#[rstest]
#[case::azure(AZURE, |objects: &mut Objects, _: &str| state_at_azure(objects, "Deny", 100, &DENIED))]
#[case::digitalocean(DIGITALOCEAN, |objects: &mut Objects, network: &str| {
    state_at_digitalocean(objects, "by-hand", ("tags", &json!([format!("vpc:{network}")])), &DENIED.map(|(port, sources)| ("deny", "tcp", port, sources)));
})]
#[case::google(GOOGLE, deny_at_google)]
fn a_denial_of_others_refuses_the_rule_it_shuts_out_and_no_other(#[case] account: Account, #[case] deny: fn(&mut Objects, &str)) -> Outcome {
    account.opened(async |world| {
        let shop = world.shop()?;
        let web = world.declare("shop", Some(opening(&shop, &[rule(443, "0.0.0.0/0")?])))?;
        let both = world.declare("shop", Some(shop))?;
        let network = both.reconcile(None, WITHIN).await?.remove(&key(Part::Network)).ok_or("the shop has no network")?.identity.id;
        world.shelf.change(|objects| deny(objects, &network));
        world.refuses(&both, None, &["by-hand"]).await?;
        web.reconcile(Some(&both), WITHIN).await?;
        world.refuses(&both, None, &["by-hand"]).await?;
        world.ends(&web, &both).await.map(drop)
    })
}

#[test]
fn a_denial_that_somebody_adds_between_a_read_and_its_write_is_refused() -> Outcome {
    let contended = Account {
        interposed: |shelf, request| {
            let is_change = *request.method() == Method::PUT && shelf.change(|objects| objects.get(request.uri().path()).is_some_and(|held| held.pointer("/properties/securityRules").is_some()));
            let answer = async move {
                shelf.change(|objects| state_at_azure(objects, "Deny", 100, &DENIED));
                shelf.answer(request.clone()).await
            };
            is_change.then(|| answer.boxed())
        },
        ..AZURE
    };
    contended.opened(async |world| {
        let [former, next] = admitting(&world.shop()?, [&[(443, "0.0.0.0/0")], &[(443, "0.0.0.0/0"), (22, "203.0.113.7/32")]])?;
        let (former, next) = (world.declare("shop", former)?, world.declare("shop", next)?);
        former.reconcile(None, WITHIN).await?;
        let refused = Report::new(next.reconcile(Some(&former), WITHIN).await.err().ok_or("a run wrote over the denial of somebody else")?).to_string();
        assert!(refused.contains("by-hand"), "the refusal names the denial: {refused}");
        Ok(())
    })
}
