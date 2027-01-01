use core::{mem::discriminant, net::Ipv4Addr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use ipnet::IpNet;
use rstest::rstest;
use serde_json::json;
use tokio::runtime::Builder;
use uuid::Uuid;
use zirbana_accounts::{Condition, Observation, Refusal, Resource, aws, aws_sdk::AccessKey};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, accounts, online};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{
    IngressRule, Integrity, Ipv6Access, NatGateway, NatGatewayCapabilities, NatGatewayRequest, Network, NetworkCapabilities, NetworkRanges, NextHop, Placement, Protocol, Route, RouteTable,
    RouteTableRequest, TimeoutSeconds,
};
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Observed, SubnetSpec, Topology};

use super::fixtures::{azure, digitalocean, google, opening, rule, spec, topology, with_subnet};

// --- [FIXTURES] ------------------------------------------------------------------------

fn aws() -> Outcome<Arc<dyn Networks>> {
    let key = AccessKey { id: "testing", secret: "testing", session_token: None };
    Ok(Arc::new(Builder::new_current_thread().enable_all().build()?.block_on(aws::Account::connect(aws::Credential::Key(key), Some("us-west-2")))))
}

fn shop(subnet: SubnetSpec) -> Outcome<NetworkSpec> { with_subnet(&spec("10.20.0.0/16", &[])?, "10.20.1.0/24", subnet) }
fn routed(destination: &str, subnet: SubnetSpec) -> Outcome<NetworkSpec> { shop(SubnetSpec { routes: BTreeMap::from([(destination.parse()?, Some("router".to_owned()))]), ..subnet }) }

fn translated(nat: NatSpec) -> Outcome<NetworkSpec> { Ok(opening(&shop(SubnetSpec { nat: Some(nat), ..SubnetSpec::default() })?, &[])) }
fn sized() -> Outcome<NetworkSpec> { translated(NatSpec { size: Some(NonZero::<u64>::MIN), ..NatSpec::default() }) }
fn behind(uplink: &str) -> Outcome<NetworkSpec> { translated(NatSpec { uplink: Some(uplink.parse()?), ..NatSpec::default() }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_subnet_outside_its_network(digitalocean, || spec("10.20.0.0/16", &["10.30.1.0/24"]), &["subnet 10.30.1.0/24"], Refusal::Invalid)]
#[case::an_ipv6_range_nobody_assigns(digitalocean, || Ok(NetworkSpec { ipv6: true, ..spec("10.20.0.0/16", &[])? }), &["network"], Refusal::Unsupported)]
#[case::internal_ipv6_in_a_network_without_it(google, || shop(SubnetSpec { ipv6: Some(Ipv6Access::Internal), ..SubnetSpec::default() }), &["subnet 10.20.1.0/24"], Refusal::Invalid)]
#[case::ipv6_in_a_subnet_whose_supplier_assigns_none(
    digitalocean,
    || shop(SubnetSpec { ipv6: Some(Ipv6Access::External), ..SubnetSpec::default() }),
    &["subnet 10.20.1.0/24"],
    Refusal::Unsupported
)]
#[case::internal_ipv6_where_its_supplier_assigns_public_ranges(
    aws,
    || Ok(NetworkSpec { ipv6: true, ..shop(SubnetSpec { ipv6: Some(Ipv6Access::Internal), ..SubnetSpec::default() })? }),
    &["subnet 10.20.1.0/24"],
    Refusal::Unsupported
)]
#[case::a_network_of_ipv6_alone(azure, || Ok(NetworkSpec { prefixes: BTreeSet::from(["fd00::/64".parse()?]), ..spec("10.20.0.0/16", &[])? }), &["network"], Refusal::Invalid)]
#[case::a_subnet_too_small_for_its_supplier(azure, || spec("10.20.0.0/16", &["10.20.1.0/30"]), &["subnet 10.20.1.0/30"], Refusal::Unsupported)]
#[case::a_range_its_supplier_keeps(digitalocean, || spec("10.246.0.0/16", &["10.246.0.0/24"]), &["subnet 10.246.0.0/24", "network"], Refusal::Unsupported)]
#[case::each_part_that_its_supplier_lacks(
    digitalocean,
    || with_subnet(&spec("10.20.0.0/16", &["10.20.1.0/24"])?, "10.20.2.0/26", SubnetSpec { routes: BTreeMap::from([("fd00::/8".parse()?, None)]), ..SubnetSpec::default() }),
    &["subnet 10.20.2.0/26", "route table for 10.20.2.0/26"],
    Refusal::Unsupported
)]
#[case::a_rule_its_supplier_does_not_filter(
    azure,
    || Ok(NetworkSpec { ingress: Some(BTreeSet::from([IngressRule { protocol: Protocol::Icmp, source: "::/0".parse()? }])), ..spec("10.20.0.0/16", &[])? }),
    &["firewall"],
    Refusal::Unsupported
)]
#[case::a_port_that_its_supplier_reads_as_all_of_them(
    digitalocean,
    || Ok(opening(&spec("10.20.0.0/16", &[])?, &[rule(0, "0.0.0.0/0")?])),
    &["firewall"],
    Refusal::Unsupported
)]
#[case::two_routes_to_one_destination(
    digitalocean,
    || routed("0.0.0.0/0", SubnetSpec { nat: Some(NatSpec { size: Some(NonZero::<u64>::MIN), ..NatSpec::default() }), ..SubnetSpec::default() }),
    &["route table for 10.20.1.0/24", "IP forwarding on router"],
    Refusal::Invalid
)]
#[case::a_way_out_through_a_machine_behind_it(
    azure,
    || routed("0.0.0.0/0", SubnetSpec { machines: BTreeSet::from(["router".to_owned()]), ..SubnetSpec::default() }),
    &["route table for 10.20.1.0/24"],
    Refusal::Invalid
)]
#[case::a_route_into_a_subnet(
    google,
    || routed("10.20.1.128/25", SubnetSpec { machines: BTreeSet::from(["router".to_owned()]), ..SubnetSpec::default() }),
    &["route table for 10.20.1.0/24"],
    Refusal::Invalid
)]
#[case::a_gateway_without_a_size(digitalocean, || translated(NatSpec::default()), &["NAT gateway for 10.20.1.0/24"], Refusal::Invalid)]
#[case::a_gateway_with_a_size_at_aws(aws, sized, &["NAT gateway for 10.20.1.0/24"], Refusal::Unsupported)]
#[case::a_gateway_with_a_size_at_google(google, sized, &["NAT gateway for 10.20.1.0/24"], Refusal::Unsupported)]
#[case::a_gateway_in_a_subnet_nobody_declares(aws, || behind("10.20.2.0/24"), &["NAT gateway for 10.20.1.0/24"], Refusal::Invalid)]
#[case::a_gateway_in_a_subnet_where_its_supplier_has_none(
    azure,
    || with_subnet(&behind("10.20.2.0/24")?, "10.20.2.0/24", SubnetSpec::default()),
    &["NAT gateway for 10.20.1.0/24"],
    Refusal::Unsupported
)]
#[case::a_gateway_behind_itself(
    aws,
    || Ok(NetworkSpec { ingress: None, ..behind("10.20.1.0/24")? }),
    &["network", "NAT gateway for 10.20.1.0/24"],
    Refusal::Invalid
)]
fn a_network_no_supplier_can_build_is_refused_without_a_request(
    #[case] networks: fn() -> Outcome<Arc<dyn Networks>>,
    #[case] declared: fn() -> Outcome<NetworkSpec>,
    #[case] parts: &[&str],
    #[case] refusal: fn(&'static str) -> Refusal,
) -> Outcome {
    let refusals = topology(&networks()?, [("shop", declared()?)]).refusals("shop");
    let refused = refusals.iter().map(|(key, error)| (key.part.to_string(), error.refusal().as_ref().map(discriminant))).collect::<Vec<_>>();
    assert_eq!(refused, parts.iter().map(|part| ((*part).to_owned(), Some(discriminant(&refusal(""))))).collect::<Vec<_>>(), "{refusals:?}");
    Ok(())
}

#[rstest]
#[case::two_private_blocks(&["10.2.0.0/16", "192.168.0.0/16"], false)]
#[case::the_first_two_of_a_private_block(&["10.0.0.0/16", "10.1.0.0/16"], true)]
#[case::both_halves_of_the_first(&["10.0.0.0/17", "10.0.128.0/17"], false)]
#[case::that_of_default_networks(&["172.31.0.0/16"], true)]
#[case::that_of_default_networks_beside_another(&["172.16.0.0/16", "172.31.0.0/16"], false)]
#[case::shared_addresses_before_those_of_benchmarks(&["100.64.0.0/16", "198.19.0.0/16"], true)]
#[case::private_addresses_beside_those_of_benchmarks(&["10.2.0.0/16", "198.19.0.0/16"], false)]
#[case::link_local(&["169.254.0.0/16"], false)]
fn a_vpc_has_the_ranges_that_aws_adds_to_its_first(#[case] ranges: &[&str], #[case] is_built: bool) -> Outcome {
    let declared = NetworkSpec { prefixes: ranges.iter().map(|range| range.parse()).collect::<Result<_, _>>()?, ..spec("10.20.0.0/16", &[])? };
    let refusals = topology(&aws()?, [("shop", declared)]).refusals("shop");
    assert_eq!(refusals.is_empty(), is_built, "{ranges:?}: {refusals:?}");
    Ok(())
}

#[rstest]
#[case::of_one_owner(digitalocean, |shop: &NetworkSpec, depot: NetworkSpec| NetworkSpec { owner: shop.owner, ..depot }, "10.30.0.0/16", &[], "network")]
#[case::at_two_suppliers(azure, |_: &NetworkSpec, depot: NetworkSpec| depot, "10.30.0.0/16", &["depot"], "peering with depot")]
#[case::with_one_range(digitalocean, |_: &NetworkSpec, depot: NetworkSpec| depot, "10.20.128.0/20", &["depot"], "peering with depot")]
#[case::where_one_peers_with_itself(digitalocean, |_: &NetworkSpec, depot: NetworkSpec| depot, "10.30.0.0/16", &["shop"], "peering with shop")]
fn networks_that_cannot_stand_together_are_refused_without_a_request(
    #[case] account: fn() -> Outcome<Arc<dyn Networks>>,
    #[case] beside: fn(&NetworkSpec, NetworkSpec) -> NetworkSpec,
    #[case] range: &str,
    #[case] peers: &[&str],
    #[case] part: &str,
) -> Outcome {
    let shop = NetworkSpec { peers: peers.iter().map(|peer| (*peer).to_owned()).collect(), ..spec("10.20.0.0/16", &[])? };
    let depot = beside(&shop, spec(range, &[])?);
    let declared = Topology::new([("shop".to_owned(), digitalocean()?, shop), ("depot".to_owned(), account()?, depot)], BTreeMap::new());
    let refusals = declared.refusals("shop");
    let refused = refusals.iter().map(|(key, error)| (key.part.to_string(), error.refusal().as_ref().map(discriminant))).collect::<Vec<_>>();
    assert_eq!(refused, [(part.to_owned(), Some(discriminant(&Refusal::Invalid(""))))], "{refusals:?}");
    Ok(())
}

#[rstest]
#[case::in_an_open_zone("us-west-2a", None, true)]
#[case::in_a_constrained_zone("us-west-2d", None, false)]
#[case::behind_a_subnet_in_an_open_zone("us-west-2d", Some("us-west-2b"), true)]
#[case::behind_a_subnet_in_a_constrained_zone("us-west-2a", Some("us-west-2d"), false)]
fn a_new_nat_gateway_needs_a_zone_that_makes_one(#[case] own: &str, #[case] beside: Option<&str>, #[case] is_made: bool) -> Outcome {
    let zones = |objects: &mut Objects| {
        for (zone, state) in [("us-west-2a", "available"), ("us-west-2b", "available"), ("us-west-2d", "constrained")] {
            objects.stock(&format!("AvailabilityZones/{zone}"), &json!({ "zoneName": zone, "zoneState": state }));
        }
    };
    online(Shelf::aws(zones), async |internet| {
        let (networks, edge): (Arc<dyn Networks>, _) = (Arc::new(accounts::aws(internet, "us-west-2").await), "10.20.2.0/24");
        let subnet = |zone: &str| SubnetSpec { location: Some(zone.to_owned()), ..SubnetSpec::default() };
        let nat = NatSpec { uplink: beside.map(|_| edge.parse()).transpose()?, ..NatSpec::default() };
        let behind = opening(&shop(SubnetSpec { nat: Some(nat), ..subnet(own) })?, &[]);
        let declared = beside.map_or_else(|| Ok(behind.clone()), |zone| with_subnet(&behind, edge, subnet(zone)))?;
        let refused = topology(&networks, [("shop", declared)]).check_gateways("shop", &Observed::default()).await.err().map(|error| error.to_string());
        assert_eq!(refused.is_none(), is_made, "{refused:?}");
        assert!(refused.is_none_or(|reason| reason.contains("us-west-2d (zones that have one: us-west-2a, us-west-2b)")), "the plan names the zones to choose from");
        Ok(())
    })
}

#[rstest]
#[case::one_of_two(NetworkRanges::Declared, &["10.20.0.0/16"], "prefixes", false)]
#[case::one_that_nobody_declares(NetworkRanges::Declared, &["10.40.0.0/16"], "prefixes", true)]
#[case::an_ipv6_range_that_nobody_declares(NetworkRanges::Declared, &["10.20.0.0/16", "10.30.0.0/16", "2001:db8::/56"], "ipv6", true)]
#[case::none_where_it_needs_one(NetworkRanges::Single, &[], "prefixes", false)]
fn a_network_takes_the_ranges_it_lacks_and_loses_none(#[case] ranges: NetworkRanges, #[case] held: &[&str], #[case] difference: &str, #[case] is_refused: bool) -> Outcome {
    let parsed = |ranges: &[&str]| ranges.iter().map(|range| range.parse()).collect::<Result<BTreeSet<IpNet>, _>>();
    let declared = NetworkSpec { prefixes: parsed(&["10.20.0.0/16", "10.30.0.0/16"])?, ..spec("10.20.0.0/16", &[])? };
    let found = Observation::new("shop", "shop", None, Condition::Ready, Network { prefixes: parsed(held)?, ..Network::default() });
    let comparison = Network::compare(&found, &&declared, NetworkCapabilities { ranges, ..NetworkCapabilities::default() });
    assert_eq!((comparison.differences.iter().map(|difference| &*difference.field).collect::<Vec<_>>(), comparison.refusal.is_some()), (vec![difference], is_refused));
    Ok(())
}

#[rstest]
#[case::in_no_subnet(Integrity::Intact, None, Some("b"), "uplink", true)]
#[case::in_one_nobody_declares(Integrity::Intact, Some("a"), None, "uplink", true)]
#[case::and_leaves_its_address_to_the_next_one(Integrity::Stale, Some("a"), Some("b"), "integrity", false)]
fn a_nat_gateway_stands(#[case] integrity: Integrity, #[case] held: Option<&str>, #[case] uplink: Option<&str>, #[case] difference: &str, #[case] is_refused: bool) {
    let placement = Placement { network: "shop".to_owned(), subnet: None };
    let addresses = BTreeSet::from([Ipv4Addr::new(203, 0, 113, 9)]);
    let gateway = NatGateway { integrity, size: None, placements: BTreeSet::from([placement]), uplink: held.map(str::to_owned), addresses, timeouts: TimeoutSeconds::default() };
    let found = Observation::new("out", "out", None, (integrity == Integrity::Intact).into(), gateway);
    let comparison = NatGateway::compare(&found, &NatGatewayRequest { network: "shop", subnet: "private", uplink, .. }, NatGatewayCapabilities::default());
    assert_eq!((comparison.differences.iter().map(|difference| &*difference.field).collect::<Vec<_>>(), comparison.refusal.is_some()), (vec![difference], is_refused));
}

#[test]
fn a_route_table_names_what_leads_elsewhere_and_no_route_that_waits_or_is_of_others() -> Outcome {
    let to = |machine: &str| NextHop::Machine(machine.to_owned());
    let held = [("10.1.0.0/16", "router", true), ("10.2.0.0/16", "former", true), ("10.3.0.0/16", "router", true), ("10.4.0.0/16", "former", true), ("10.5.0.0/16", "router", false)];
    let held = held.map(|(destination, machine, owned)| Ok(Route { destination: destination.parse()?, id: destination.to_owned(), next_hop: Some(to(machine)), owned, ready: true }));
    let table = RouteTable { network: "shop".to_owned(), subnets: ["private".to_owned()].into(), routes: held.into_iter().collect::<Outcome<_>>()?, ..RouteTable::default() };
    let declared = ["10.1.0.0/16", "10.2.0.0/16", "10.6.0.0/16"].map(|destination| Ok((destination.parse::<IpNet>()?, Some(to("router")))));
    let request = RouteTableRequest { owner: Uuid::nil(), network: "shop", subnet: "private", routes: declared.into_iter().collect::<Outcome<_>>()?, unresolved: ["10.4.0.0/16".parse()?].into(), .. };
    let compared = RouteTable::compare(&Observation::new("table", "table", None, Condition::Ready, table), &request, ()).differences;
    let [router, former, nothing] = [json!(to("router")), json!(to("former")), json!(null)];
    let told = compared.iter().map(|difference| (&*difference.field, &difference.desired, &difference.observed)).collect::<HashSet<_>>();
    assert_eq!(told, [("routes.10.2.0.0/16", &router, &former), ("routes.10.3.0.0/16", &nothing, &router), ("routes.10.6.0.0/16", &router, &nothing)].into());
    Ok(())
}
