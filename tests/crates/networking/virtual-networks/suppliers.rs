use core::assert_matches;
use core::future::ready;
use core::iter;
use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, sync::Arc};

use futures::TryStreamExt;
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::{Method, StatusCode};
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Operation, Refusal, Supplier};
use zirbana_accounts_tests::{Cloud, Internet, Loss, Objects, Outcome, Shelf, accounts, bought, converges, keeps_the_contract, online, reply, swept};
use zirbana_faults::{Failpoint, Fault};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{
    Firewall, FirewallRequest, IngressRule, Ipv6Access, NatGateway, NatGatewayRequest, Network, NextHop, Peering, PeeringRequest, Protocol, Reach, Subnet, SubnetRequest,
};
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Observed, Part, SubnetSpec, Topology};

use super::fixtures::{WITHIN, azure, digitalocean, google, held, key, opening, outward, rule, settled, spec, suppliers, topology, trading, with_subnet};

// --- [FIXTURES] ------------------------------------------------------------------------

const AZURE: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network";

const DENIED: [(&str, &[&str]); 2] = [("22", &["0.0.0.0/1", "128.0.0.0/1"]), ("443", &["198.51.100.9/32"])];

fn firewall(observed: &Observed) -> Outcome<&Firewall> { Ok(observed.values().find_map(|found| found.observed.try_as_firewall_ref()).ok_or("the network has no firewall")?) }

async fn refuses(internet: &Internet, declared: &Topology, previous: Option<&Topology>, reason: &str) -> Outcome {
    internet.written();
    let refused = Report::new(declared.reconcile(previous, WITHIN).await.err().ok_or("a run settled what somebody else decides")?).to_string();
    assert!(refused.contains(reason), "the refusal names {reason}: {refused}");
    assert_eq!(internet.written(), 0, "nothing is written before the refusal");
    Ok(())
}

// --- [RULES_BY_HAND]

fn edit_azure(objects: &mut Objects, change: impl Fn(Vec<Value>) -> Vec<Value>) {
    let stated = |group: &Value| group.pointer("/properties/securityRules").and_then(Value::as_array).cloned().unwrap_or_default();
    let groups = objects.rows(&format!("{AZURE}/networksecuritygroups")).map(|(path, group)| (path.clone(), stated(group))).collect_vec();
    for (path, rules) in groups {
        objects.edit(&path, &json!({ "properties": { "securityRules": change(rules) } }));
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
    edit_azure(objects, |mut rules| {
        let priorities = rules.iter_mut().filter_map(|rule| rule.pointer_mut("/properties/priority"));
        priorities.filter(|priority| priority.as_u64() >= Some(first)).for_each(|priority| *priority = json!(priority.as_u64().map(|held| held + 100)));
        iter::chain(rules, added.clone()).collect()
    });
}

fn state_at_digitalocean(objects: &mut Objects, network: &str, rules: &[Value]) {
    objects.stock("firewalls", "firewalls/by-hand", &json!({ "id": "by-hand", "name": "by-hand", "tags": [format!("vpc:{network}")], "inbound_rules": rules }));
}

fn deny_at_azure(objects: &mut Objects, _: &str) { state_at_azure(objects, "Deny", 100, &DENIED); }

fn deny_at_digitalocean(objects: &mut Objects, network: &str) {
    state_at_digitalocean(objects, network, &DENIED.map(|(port, sources)| json!({ "action": "deny", "protocol": "tcp", "ports": port, "sources": { "addresses": sources } })));
}

fn deny_at_google(objects: &mut Objects, network: &str) {
    for (port, sources) in DENIED {
        let (name, denied) = (format!("by-hand-{port}"), json!([{ "IPProtocol": "tcp", "ports": [port] }]));
        let native = json!({ "id": port, "name": name, "network": network, "priority": 100, "sourceRanges": sources, "denied": denied });
        objects.stock("firewalls", &format!("compute/v1/projects/prod/global/firewalls/{name}"), &native);
    }
}

fn govern(objects: &mut Objects, order: &str) {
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
    objects.publish("getEffectiveFirewalls", &json!({ "firewallPolicys": policies }));
    objects.publish("networks", &json!({ "networkFirewallPolicyEnforcementOrder": order }));
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHANGES]

#[rstest]
#[case::azure(azure, &[])]
#[case::digitalocean(digitalocean, &[])]
#[case::google(google, &[Ipv4Addr::new(203, 0, 113, 9)])]
fn a_supplier_keeps_the_contract(#[case] networks: fn() -> Outcome<Arc<dyn Networks>>, #[case] addresses: &[Ipv4Addr]) -> Outcome {
    online(suppliers(), async |internet| {
        let (account, prefix) = (networks()?, "10.20.1.0/24".parse::<IpNet>()?);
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

#[rstest]
fn networks_end_as_declared_after_a_cut_at_any_write(#[values(azure, digitalocean, google)] networks: fn() -> Outcome<Arc<dyn Networks>>) -> Outcome {
    online(suppliers(), async |internet| {
        let networks = networks()?;
        let ([(_, shop), warehouse], before) = (trading(&*networks)?, held(&*networks).await?);
        let declared = |shop: NetworkSpec| topology(&networks, [("shop", shop), warehouse.clone()]);
        let (whole, bare) = (declared(shop.clone())?, declared(NetworkSpec { ingress: None, ..shop.clone() })?);
        let wide = declared(opening(&shop, &[rule(443, "0.0.0.0/0")?, rule(22, "203.0.113.0/24")?]))?;
        let built = async || Ok(whole.reconcile(None, WITHIN).await.map(drop)?);
        let left = async |(): &()| settled(&whole, &*networks).await;
        converges(internet, async || Ok(()), async |()| Ok(whole.reconcile(None, WITHIN).await.map(drop)?), left).await?;
        converges(internet, async || Ok(wide.reconcile(None, WITHIN).await.map(drop)?), async |()| Ok(whole.reconcile(Some(&wide), WITHIN).await.map(drop)?), left).await?;

        let observed = whole.observe(whole.keys()).await?;
        let firewall = firewall(&observed)?;
        for (range, reach) in [("10.20.0.0/16", Reach::Network), ("10.30.0.0/16", Reach::Peers)] {
            let inside = IngressRule { protocol: Protocol::Any, source: range.parse()? };
            let is_admitted = Supplier::<Network>::capabilities(&*networks).admits >= reach || firewall.admits(&inside);
            assert!(is_admitted, "machines of a network and of its peers reach each other: {firewall:?}");
        }
        let inward = declared(NetworkSpec { subnets: spec("10.20.0.0/16", &["10.20.1.0/24"])?.subnets, ..shop.clone() })?;
        let observed = inward.reconcile(Some(&whole), WITHIN).await?;
        let gateways = networks.discover().try_filter(|found| ready(found.owner.is_some())).try_filter_map(|found| ready(Ok(found.observed.try_as_nat_gateway()))).try_collect::<Vec<_>>().await?;
        assert_eq!((inward.changes("shop", &observed)?, gateways), (Vec::new(), Vec::new()), "a subnet keeps its firewall when its NAT gateway leaves");

        let closed = async |(): &()| {
            let firewalls = networks.discover().try_collect::<Vec<_>>().await?.into_iter().filter_map(|found| found.observed.try_as_firewall());
            let open = firewalls.flat_map(|found| found.ingress).filter(|admitted| admitted.protocol != Protocol::Any).collect_vec();
            assert_eq!(open, [], "withdrawn ingress rules close");
            held(&*networks).await
        };
        converges(internet, built, async |()| Ok(bare.reconcile(Some(&whole), WITHIN).await.map(drop)?), closed).await?;
        let gone = async |(): &()| {
            assert_eq!(held(&*networks).await?, before, "what stood before the networks is left");
            Ok(())
        };
        converges(internet, built, async |()| Ok(Topology::default().reconcile(Some(&whole), WITHIN).await.map(drop)?), gone).await
    })
}

#[rstest]
fn operators_stay_inside_while_a_firewall_arrives(#[values(azure, digitalocean)] networks: fn() -> Outcome<Arc<dyn Networks>>) -> Outcome {
    online(suppliers(), async |internet| {
        let (networks, ssh) = (networks()?, rule(22, "203.0.113.7/32")?);
        let [(_, shop), warehouse] = trading(&*networks)?;
        let bare = topology(&networks, [("shop", NetworkSpec { ingress: None, ..shop.clone() }), warehouse.clone()])?;
        let whole = topology(&networks, [("shop", shop), warehouse])?;
        let arrives = async |point: &Arc<Failpoint>| {
            internet.reset().await?;
            bare.reconcile(None, WITHIN).await?;
            let cut = internet.losing_writes(point, Loss::Closed, whole.reconcile(Some(&bare), WITHIN)).await;
            let owned = networks.discover().try_filter(|found| ready(found.owner.is_some())).try_filter_map(|found| ready(Ok(found.observed.try_as_firewall()))).try_collect::<Vec<_>>().await?;
            let is_guarding = |firewall: &Firewall| !firewall.exposes_machines && firewall.subnets.as_ref().is_none_or(|behind| !behind.is_empty());
            let closed = owned.into_iter().filter(|firewall| is_guarding(firewall) && !firewall.admits(&ssh)).collect_vec();
            assert_eq!(closed, [], "{point}: a firewall stands in front of machines before it admits their operators, after {:?}", cut.err());
            Ok(())
        };
        swept(Fault::LostReply, arrives).await
    })
}

#[rstest]
fn a_subnet_moves_to_another_range_without_an_overlap_or_a_closed_door(#[values(azure, digitalocean, google)] networks: fn() -> Outcome<Arc<dyn Networks>>) -> Outcome {
    online(suppliers(), async |internet| {
        let (networks, ssh) = (networks()?, rule(22, "203.0.113.7/32")?);
        let shop = opening(&spec("10.20.0.0/16", &["10.20.1.0/24"])?, &[ssh]);
        let [former, moved] = ["10.20.2.0/24", "10.20.2.0/23"].map(|range| {
            let subnet = SubnetSpec { nat: Some(outward(&*networks)), ..SubnetSpec::default() };
            Outcome::Ok(topology(&networks, [("shop", with_subnet(&shop, range, subnet)?)])?)
        });
        let (former, moved) = (former?, moved?);
        let gives_way = async |point: &Arc<Failpoint>| {
            internet.reset().await?;
            former.reconcile(None, WITHIN).await?;
            let leaving = moved.removals(&former, &moved.observe(moved.keys()).await?).await?;
            assert!(leaving.contains_key(&key(Part::Subnet("10.20.2.0/24".parse()?))), "the plan names the subnet that leaves: {leaving:?}");
            let cut = internet.losing_writes(point, Loss::Closed, moved.reconcile(Some(&former), WITHIN)).await;
            let held = networks.discover().try_filter(|found| ready(found.owner.is_some())).map_ok(|found| found.observed).try_collect::<Vec<_>>().await?;
            let ranges = held.iter().filter_map(|held| held.try_as_subnet_ref()).flat_map(|subnet| &subnet.prefixes);
            let shared = ranges.array_combinations().filter(|[one, other]| one.contains(*other) || other.contains(*one)).collect_vec();
            let closed = held.iter().filter_map(|held| held.try_as_firewall_ref()).filter(|firewall| !firewall.admits(&ssh)).collect_vec();
            assert_eq!((shared, closed), (Vec::new(), Vec::new()), "{point}: subnets share a range, or operators are shut out, after {:?}", cut.err());
            let settled = moved.reconcile(Some(&former), WITHIN).await?;
            let left = moved.removals(&former, &settled).await?;
            assert_eq!((moved.changes("shop", &settled)?, left), (Vec::new(), Observed::default()), "{point}: the next run finishes the move");
            Ok(())
        };
        swept(Fault::LostReply, gives_way).await
    })
}

#[rstest]
#[case::google(
    Shelf::google(|_| ()),
    google,
    (Method::POST, "addPeering"),
    (StatusCode::BAD_REQUEST, r#"{"error":{"code":400,"message":"There is a peering operation in progress on the local or peer network. Try again later."}}"#)
)]
#[case::digitalocean(
    Shelf::digitalocean(|_| ()),
    digitalocean,
    (Method::DELETE, "/v2/vpcs/"),
    (StatusCode::FORBIDDEN, r#"{"id":"forbidden","message":"Can not delete VPC with members"}"#)
)]
fn a_network_waits_for_the_work_a_provider_still_does_on_it(
    #[case] shelf: Shelf,
    #[case] networks: fn() -> Outcome<Arc<dyn Networks>>,
    #[case] (method, place): (Method, &'static str),
    #[case] (status, body): (StatusCode, &'static str),
) -> Outcome {
    let busy = shelf.answering(1, move |request| (*request.method() == method && request.uri().path().contains(place)).then(|| reply(status, body)));
    online(busy, async |_| {
        let shop = NetworkSpec { peers: BTreeSet::from(["warehouse".to_owned()]), ..spec("10.20.0.0/16", &[])? };
        let declared = topology(&networks()?, [("shop", shop), ("warehouse", spec("10.30.0.0/16", &[])?)])?;
        declared.reconcile(None, WITHIN).await?;
        Topology::default().reconcile(Some(&declared), WITHIN).await?;
        Ok(())
    })
}

#[rstest]
#[case::a_security_group(
    Shelf::azure(|_| ()),
    azure,
    |shop: &NetworkSpec| Ok(Some(opening(shop, &[]))),
    |objects: &mut Objects, _: &str, [_, last]: [&str; 2]| {
        let group = format!("{AZURE}/networksecuritygroups/by-hand");
        objects.stock("networkSecurityGroups", &group, &json!({ "id": format!("/{group}"), "name": "by-hand", "etag": "1", "location": "westus" }));
        objects.edit(last.trim_start_matches('/'), &json!({ "properties": { "networkSecurityGroup": { "id": format!("/{group}") } } }));
    },
    "by-hand"
)]
#[case::an_endpoint_in_a_subnet_whose_range_moves(
    Shelf::azure(|_| ()),
    azure,
    |shop: &NetworkSpec| Ok(Some(NetworkSpec { subnets: spec("10.20.0.0/16", &["10.20.1.0/24", "10.20.2.0/23"])?.subnets, ..shop.clone() })),
    |objects: &mut Objects, _: &str, [_, last]: [&str; 2]| {
        objects.edit(last.trim_start_matches('/'), &json!({ "properties": { "privateEndpoints": [{ "id": format!("/{AZURE}/privateendpoints/by-hand") }] } }));
    },
    "by-hand"
)]
#[case::a_machine_in_the_default_subnet(
    Shelf::digitalocean(|_| ()),
    digitalocean,
    |_: &NetworkSpec| Ok(None),
    |objects: &mut Objects, network: &str, [default, _]: [&str; 2]| objects.stock("members", &format!("vpcs/{network}/subnets/{default}/members/7"), &json!({ "urn": "do:droplet:7" })),
    "machine 7"
)]
#[case::a_subnet(
    Shelf::digitalocean(|_| ()),
    digitalocean,
    |_: &NetworkSpec| Ok(None),
    |objects: &mut Objects, network: &str, _: [&str; 2]| {
        objects.stock("subnets", &format!("vpcs/{network}/subnets/by-hand"), &json!({ "id": "by-hand", "name": "by-hand", "ip_range": "10.20.9.0/24", "region": "fra1" }));
    },
    "subnet by-hand"
)]
fn what_somebody_else_has_in_the_way_is_named_before_the_first_write(
    #[case] shelf: Shelf,
    #[case] networks: fn() -> Outcome<Arc<dyn Networks>>,
    #[case] next: fn(&NetworkSpec) -> Outcome<Option<NetworkSpec>>,
    #[case] by_hand: fn(&mut Objects, &str, [&str; 2]),
    #[case] name: &str,
) -> Outcome {
    let shelf = Arc::new(shelf);
    online(Arc::clone(&shelf), async |internet| {
        let (networks, ranges) = (networks()?, ["10.20.1.0/24", "10.20.2.0/24"]);
        let shop = spec("10.20.0.0/16", &ranges)?;
        let former = topology(&networks, [("shop", shop.clone())])?;
        let observed = former.reconcile(None, WITHIN).await?;
        let id = |part: Part| observed.get(&key(part)).map(|found| found.identity.id.as_str()).ok_or("a part of the shop is missing");
        let [first, last] = ranges.map(|range| range.parse().map(Part::Subnet));
        let (network, subnets) = (id(Part::Network)?, [id(first?)?, id(last?)?]);
        shelf.change(|objects| by_hand(objects, network, subnets));
        refuses(internet, &topology(&networks, next(&shop)?.map(|shop| ("shop", shop)))?, Some(&former), name).await
    })
}

// --- [GATEWAYS]

#[test]
fn a_public_address_leaves_with_the_azure_gateway_it_was_bought_for() -> Outcome {
    let shelf = Arc::new(Shelf::azure(|_| ()));
    online(Arc::clone(&shelf), async |internet| {
        let networks = azure()?;
        let declared = topology(&networks, trading(&*networks)?)?;
        let addresses = || shelf.change(|objects| objects.rows(&format!("{AZURE}/publicipaddresses")).count());
        let built = async || {
            declared.reconcile(None, WITHIN).await?;
            assert_eq!(addresses(), 1, "a gateway without a stated address gets one");
            Ok(())
        };
        let gone = async |(): &()| {
            assert_eq!(addresses(), 0, "an address nobody uses still costs money");
            Ok(())
        };
        converges(internet, built, async |()| Ok(Topology::default().reconcile(Some(&declared), WITHIN).await.map(drop)?), gone).await
    })
}

#[test]
fn a_missing_machine_leaves_the_nat_route_in_place() -> Outcome {
    online(Shelf::digitalocean(|_| ()), async |_| {
        let (networks, prefix) = (digitalocean()?, "10.20.2.0/24");
        let subnet = SubnetSpec {
            nat: Some(outward(&*networks)),
            machines: BTreeSet::from(["router".to_owned()]),
            routes: BTreeMap::from([("192.168.0.0/16".parse()?, Some("router".to_owned()))]),
            ..SubnetSpec::default()
        };
        let shop = with_subnet(&opening(&spec("10.20.0.0/16", &["10.20.1.0/24"])?, &[rule(22, "203.0.113.7/32")?]), prefix, subnet)?;
        let observed = topology(&networks, [("shop", shop)])?.reconcile(None, WITHIN).await?;
        let gateway = observed.get(&key(Part::NatGateway(prefix.parse()?))).ok_or("missing NAT gateway")?;
        let routes =
            observed.values().filter_map(|found| found.observed.try_as_route_table_ref()).flat_map(|table| &table.routes).map(|route| (route.destination, route.next_hop.clone())).collect_vec();
        assert_eq!(routes, [("0.0.0.0/0".parse()?, Some(NextHop::NatGateway(gateway.identity.id.clone())))]);
        Ok(())
    })
}

#[test]
fn a_google_gateway_stands_in_the_region_of_its_subnet() -> Outcome {
    online(Shelf::google(|_| ()), async |_| {
        let subnet = SubnetSpec { location: Some("us-central1".to_owned()), nat: Some(NatSpec::default()), ..SubnetSpec::default() };
        let declared = topology(&google()?, [("shop", with_subnet(&spec("10.20.0.0/16", &[])?, "10.20.2.0/24", subnet)?)])?;
        let settled = declared.reconcile(None, WITHIN).await?;
        assert_eq!(declared.changes("shop", &settled)?, [], "a gateway outside the region of the account is read as its subnet is");
        Ok(())
    })
}

#[rstest]
#[case::for_the_network_alone(Ipv6Access::Internal)]
#[case::for_everybody(Ipv6Access::External)]
fn a_google_subnet_takes_an_ipv6_range_later_and_never_gives_it_back(#[case] access: Ipv6Access) -> Outcome {
    online(Shelf::google(|objects| objects.publish("networks", &json!({ "internalIpv6Range": "fd20:1:2::/48" }))), async |internet| {
        let (networks, shop) = (google()?, NetworkSpec { ipv6: true, ..opening(&spec("10.20.0.0/16", &[])?, &[]) });
        let declared = |ipv6| Outcome::Ok(topology(&networks, [("shop", with_subnet(&shop, "10.20.1.0/24", SubnetSpec { ipv6, ..SubnetSpec::default() })?)])?);
        let (plain, dual) = (declared(None)?, declared(Some(access))?);
        plain.reconcile(None, WITHIN).await?;
        let observed = dual.reconcile(Some(&plain), WITHIN).await?;
        assert_eq!(dual.changes("shop", &observed)?, [], "the subnet has the range");
        let inside = IngressRule { protocol: Protocol::Any, source: "fd20::/20".parse()? };
        assert_eq!(firewall(&observed)?.admits(&inside), access == Ipv6Access::Internal, "machines reach each other at the addresses that stay inside");
        internet.written();
        let refusal = plain.reconcile(Some(&dual), WITHIN).await.err().and_then(|error| error.refusal());
        assert_matches!((refusal, internet.written()), (Some(Refusal::Unsupported(_)), 0));
        Ok(())
    })
}

// --- [FIREWALLS]

#[test]
fn every_droplet_stands_behind_the_firewall_and_a_rule_for_one_opens_nothing_for_all() -> Outcome {
    let tag = format!("vpc:{}", Uuid::from_u128(1));
    let every = tag.clone();
    let shelf = Arc::new(Shelf::digitalocean(move |objects| {
        for (id, size) in [(8, "s-1vcpu-1gb"), (9, "gpu-h100x1-80gb")] {
            objects.stock("droplets", &format!("droplets/{id}"), &json!({ "id": id, "vpc_uuid": Uuid::from_u128(1), "size_slug": size, "tags": [] }));
        }
        let stated = |action: &str, port: &str| json!({ "action": action, "protocol": "tcp", "ports": port, "sources": { "addresses": ["0.0.0.0/0"] } });
        objects.stock("firewalls", "firewalls/one", &json!({ "id": "one", "name": "one", "droplet_ids": [8], "inbound_rules": [stated("allow", "5432")] }));
        objects.stock("firewalls", "firewalls/every", &json!({ "id": "every", "name": "every", "tags": [every], "inbound_rules": [stated("allow", "8080"), stated("deny", "25")] }));
    }));
    online(Arc::clone(&shelf), async |_| {
        let shared = rule(8080, "203.0.113.7/32")?;
        let declared = topology(&digitalocean()?, [("shop", opening(&spec("10.20.0.0/16", &["10.20.0.0/16"])?, &[rule(22, "203.0.113.7/32")?, shared]))])?;
        let observed = declared.reconcile(None, WITHIN).await?;
        let held = firewall(&observed)?;
        let told = (&held.unmanaged, held.undecoded.len());
        assert_eq!(told, (&BTreeSet::from([rule(8080, "0.0.0.0/0")?]), 2), "a rule for one Droplet is none of the network, and a denial of one port hides no other: {held:?}");
        let guarded = shelf.change(|objects| {
            objects.remove("firewalls/every");
            objects.rows("droplets").filter(|(_, droplet)| droplet["tags"].as_array().is_some_and(|tags| tags.contains(&json!(tag)))).count()
        });
        assert_eq!(guarded, 2, "a Droplet and a GPU Droplet of the network stand behind its firewall");
        let changed = declared.observe(declared.keys()).await?;
        assert!(!firewall(&changed)?.admits(&shared), "opening SSH copied another owner's rule");
        Ok(())
    })
}

#[rstest]
#[case::azure(Shelf::azure(|_| ()), azure, deny_at_azure)]
#[case::digitalocean(Shelf::digitalocean(|_| ()), digitalocean, deny_at_digitalocean)]
#[case::google(Shelf::google(|_| ()), google, deny_at_google)]
fn a_rule_that_somebody_else_denies_is_told_and_refused(#[case] shelf: Shelf, #[case] networks: fn() -> Outcome<Arc<dyn Networks>>, #[case] deny: fn(&mut Objects, &str)) -> Outcome {
    let shelf = Arc::new(shelf);
    online(Arc::clone(&shelf), async |internet| {
        let (networks, shop) = (networks()?, spec("10.20.0.0/16", &["10.20.0.0/20"])?);
        let (ssh, web) = (rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?);
        let (both, narrowed) = (topology(&networks, [("shop", opening(&shop, &[ssh, web]))])?, topology(&networks, [("shop", opening(&shop, &[web]))])?);
        let network = both.reconcile(None, WITHIN).await?.remove(&key(Part::Network)).ok_or("the shop has no network")?.identity.id;
        shelf.change(|objects| deny(objects, &network));
        let observed = both.observe(both.keys()).await?;
        let held = firewall(&observed)?;
        assert_eq!([ssh, web].map(|rule| held.admits(&rule)), [false, true], "a denial shuts out what it covers, and nothing it leaves a part of: {held:?}");
        refuses(internet, &both, None, "by-hand").await?;
        narrowed.reconcile(Some(&both), WITHIN).await?;
        refuses(internet, &both, None, "by-hand").await
    })
}

#[test]
fn a_withdrawn_ingress_closes_behind_a_denial_of_all_traffic() -> Outcome {
    let shelf = Arc::new(Shelf::digitalocean(|_| ()));
    online(Arc::clone(&shelf), async |_| {
        let (networks, shop) = (digitalocean()?, spec("10.20.0.0/16", &[])?);
        let open = topology(&networks, [("shop", opening(&shop, &[rule(22, "203.0.113.7/32")?]))])?;
        let network = open.reconcile(None, WITHIN).await?.remove(&key(Part::Network)).ok_or("the shop has no network")?.identity.id;
        let denials = ["tcp", "udp", "icmp"].map(|protocol| json!({ "action": "deny", "protocol": protocol, "ports": "0", "sources": { "addresses": ["0.0.0.0/0"] } }));
        shelf.change(|objects| state_at_digitalocean(objects, &network, &denials));
        let closed = topology(&networks, [("shop", shop)])?.reconcile(Some(&open), WITHIN).await?;
        let inside = IngressRule { protocol: Protocol::Any, source: "10.20.0.0/16".parse()? };
        assert_eq!(firewall(&closed)?.ingress, BTreeSet::from([inside]), "the declared rule closes, and machines of the network keep reaching each other");
        Ok(())
    })
}

#[rstest]
#[case::as_https_joins_ssh((22, "203.0.113.7/32"), (443, "0.0.0.0/0"))]
#[case::as_ssh_joins_https((443, "0.0.0.0/0"), (22, "203.0.113.7/32"))]
fn a_rule_azure_admits_stays_before_a_denial(#[case] (port, source): (u16, &str), #[case] (added, origin): (u16, &str)) -> Outcome {
    let shelf = Arc::new(Shelf::azure(|_| ()));
    online(Arc::clone(&shelf), async |_| {
        let (networks, shop) = (azure()?, spec("10.20.0.0/16", &["10.20.0.0/20"])?);
        let (held, added) = (rule(port, source)?, rule(added, origin)?);
        topology(&networks, [("shop", opening(&shop, &[held]))])?.reconcile(None, WITHIN).await?;
        shelf.change(|objects| state_at_azure(objects, "Deny", 101, &[(&port.to_string(), &["0.0.0.0/0"])]));
        let observed = topology(&networks, [("shop", opening(&shop, &[held, added]))])?.reconcile(None, WITHIN).await?;
        assert!(firewall(&observed)?.admits(&held), "{held} went behind a denial that stood after it: {observed:?}");
        Ok(())
    })
}

#[test]
fn a_change_at_azure_meets_what_somebody_did_since_the_plan() -> Outcome {
    let shelf = Arc::new(Shelf::azure(|_| ()));
    online(Arc::clone(&shelf), async |internet| {
        let (account, networks) = (accounts::azure(Some("shop"), Some("westus"))?, azure()?);
        let (prefix, shop) = ("10.20.0.0/20".parse()?, spec("10.20.0.0/16", &["10.20.0.0/20"])?);
        let (ssh, web) = (rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?);
        let subnet = topology(&networks, [("shop", opening(&shop, &[]))])?.reconcile(None, WITHIN).await?.remove(&key(Part::Subnet(prefix))).ok_or("the network has no subnet")?.identity.id;
        let before = Supplier::<Firewall>::list(&account).try_next().await?.ok_or("the network has no firewall")?;
        let expose = |objects: &mut Objects| drop(objects.edit(subnet.trim_start_matches('/'), &json!({ "properties": { "networkSecurityGroup": null } })).cloned());
        shelf.change(|objects| {
            expose(objects);
            edit_azure(objects, |_| Vec::new());
            state_at_azure(objects, "Allow", 150, &[("22", &["203.0.113.0/24"])]);
            state_at_azure(objects, "Deny", 101, &[("443", &["0.0.0.0/0"])]);
        });
        let wanted = FirewallRequest { owner: before.owning_request().ok_or("missing firewall owner")?, network: &before.identity.id, ingress: BTreeSet::from([ssh]), .. };
        internet.written();
        let pending = account.apply(&before, &wanted, Uuid::new_v4()).await?;
        assert_eq!((pending, internet.written()), (Operation::default(), 0), "the office rule appeared after discovery and already covers SSH");
        let observed = topology(&networks, [("shop", opening(&shop, &[ssh, web]))])?.reconcile(None, WITHIN).await?;
        let held = firewall(&observed)?;
        assert_eq!((held.admits(&ssh), &held.ingress), (true, &BTreeSet::from([web])));
        shelf.change(expose);
        let wanted = FirewallRequest { subnets: BTreeMap::from([(prefix, subnet.as_str())]), ..wanted };
        internet.written();
        drop(account.apply(&before, &wanted, Uuid::new_v4()).await?);
        let attached = Supplier::<Firewall>::list(&account).try_next().await?.ok_or("the network has no firewall")?;
        assert_eq!((attached.observed.covers(wanted.subnets.keys()), internet.written()), (true, 1), "the subnet lost its group after discovery");
        Ok(())
    })
}

#[rstest]
#[case::after_the_rules_of_the_network(
    "AFTER_CLASSIC_FIREWALL",
    &[(443, "0.0.0.0/0", true), (8443, "0.0.0.0/0", true), (9100, "198.51.100.4/32", false)],
    (22, "203.0.113.7/32"),
    "deny by rule 3 of baseline: tcp 22 from 0.0.0.0/0"
)]
#[case::before_the_rules_of_the_network("BEFORE_CLASSIC_FIREWALL", &[], (8443, "0.0.0.0/0"), "deny by rule 2 of team: tcp 8443 from 0.0.0.0/0")]
#[case::in_the_region_of_a_subnet("BEFORE_CLASSIC_FIREWALL", &[], (5432, "0.0.0.0/0"), "deny by rule 1 of edge: tcp 5432 from 0.0.0.0/0")]
fn google_tells_what_a_firewall_policy_decides(#[case] order: &'static str, #[case] opened: &[(u16, &str, bool)], #[case] (port, source): (u16, &str), #[case] reason: &str) -> Outcome {
    online(Shelf::google(move |objects| govern(objects, order)), async |internet| {
        let (networks, shop, closed) = (google()?, spec("10.20.0.0/16", &["10.20.0.0/20"])?, rule(port, source)?);
        let rules = opened.iter().map(|&(port, source, _)| rule(port, source)).collect::<Result<Vec<_>, _>>()?;
        let open = topology(&networks, [("shop", opening(&shop, &rules))])?;
        let observed = open.reconcile(None, WITHIN).await?;
        let held = firewall(&observed)?;
        let told = rules.iter().map(|rule| (held.admits(rule), held.ingress.contains(rule))).collect_vec();
        assert_eq!(told, opened.iter().map(|&(.., is_ours)| (true, is_ours)).collect_vec(), "what a policy admits already needs no rule: {held:?}");
        assert!(!held.admits(&closed), "a policy closes {closed}: {held:?}");
        refuses(internet, &topology(&networks, [("shop", opening(&shop, &[closed]))])?, Some(&open), reason).await
    })
}
