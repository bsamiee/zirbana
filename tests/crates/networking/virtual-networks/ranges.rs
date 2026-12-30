use core::{error::Error, net::Ipv4Addr};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::{Difference, Observation, Provider, Resource};
use zirbana_virtual_networks::resources::{
    Ipv6Access, Ipv6Assignment, NatGateway, NatGatewayCapabilities, NatGatewayRequest, Network, NetworkCapabilities, NetworkRanges, Placement, State, Subnet, SubnetCapabilities, SubnetRequest,
    TimeoutSeconds,
};
use zirbana_virtual_networks::topology::{NetworkSpec, Source};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::the_declared_ones(NetworkRanges::Declared, &["10.20.0.0/16"], &["10.20.0.0/16"], false, true, false)]
#[case::without_one_of_them(NetworkRanges::Declared, &["10.20.0.0/16", "10.30.0.0/16"], &["10.20.0.0/16"], false, false, false)]
#[case::with_one_nobody_declares(NetworkRanges::Declared, &["10.30.0.0/16"], &["10.20.0.0/16"], false, false, true)]
#[case::with_an_assigned_ipv6_range(NetworkRanges::Declared, &["10.20.0.0/16"], &["10.20.0.0/16", "2001:db8::/56"], true, true, false)]
#[case::with_an_ipv6_range_nobody_declares(NetworkRanges::Declared, &["10.20.0.0/16"], &["10.20.0.0/16", "2001:db8::/56"], false, false, true)]
#[case::one_within_the_declared(NetworkRanges::Single, &["10.20.0.0/16"], &["10.20.0.0/20"], false, true, false)]
#[case::none_where_it_needs_one(NetworkRanges::Single, &["10.20.0.0/16"], &[], false, false, false)]
#[case::none_where_its_subnets_have_them(NetworkRanges::OfSubnets, &["10.20.0.0/16"], &[], false, true, false)]
fn a_network_holds_the_ranges(
    #[case] ranges: NetworkRanges,
    #[case] declared: &[&str],
    #[case] held: &[&str],
    #[case] ipv6: bool,
    #[case] is_covered: bool,
    #[case] is_refused: bool,
) -> Result<(), Box<dyn Error>> {
    let [declared, held] = [declared, held].map(|ranges| ranges.iter().map(|range| range.parse::<IpNet>()).collect::<Result<BTreeSet<_>, _>>());
    let (declared, held) = (declared?, held?);
    let spec = NetworkSpec { owner: Uuid::from_u128(4), source: Source::Create, prefixes: declared.clone(), ipv6, subnets: BTreeMap::new(), peers: BTreeSet::new(), ingress: None };
    let found = Observation::new("shop", "shop", None, true, Network { prefixes: held.clone(), ..Network::default() });
    let comparison = Network::compare(&found, &&spec, Provider::Azure, NetworkCapabilities { ranges, ..NetworkCapabilities::default() });
    let difference = (!is_covered).then(|| Difference::new("prefixes", &declared, &held));
    assert_eq!((comparison.differences, comparison.refusal.is_some()), (Vec::from_iter(difference), is_refused), "ranges only grow");
    Ok(())
}

#[rstest]
#[case::where_it_is_declared(State::Active, Some("a"), Some("a"), &[], false)]
#[case::in_another_subnet(State::Active, Some("a"), Some("b"), &["uplink"], true)]
#[case::in_no_subnet(State::Active, None, Some("b"), &["uplink"], true)]
#[case::in_one_nobody_declares(State::Active, Some("a"), None, &["uplink"], true)]
#[case::and_leaves_its_address_to_the_next_one(State::Stale, Some("a"), Some("b"), &["state"], false)]
fn a_nat_gateway_stands(#[case] state: State, #[case] held: Option<&str>, #[case] uplink: Option<&str>, #[case] differences: &[&str], #[case] is_refused: bool) -> Result<(), Box<dyn Error>> {
    let placement = Placement { network: "shop".to_owned(), subnet: None, default_gateway: false };
    let addresses = BTreeSet::from(["203.0.113.9".parse::<Ipv4Addr>()?]);
    let gateway = NatGateway { state, size: None, placements: BTreeSet::from([placement]), uplink: held.map(str::to_owned), addresses, timeouts: TimeoutSeconds::default() };
    let (found, any) = (Observation::new("out", "out", None, state == State::Active, gateway), BTreeSet::new());
    let wanted = NatGatewayRequest { network: "shop", subnet: "private", zone: None, uplink, size: None, addresses: &any, timeouts: TimeoutSeconds::default() };
    let comparison = NatGateway::compare(&found, &wanted, Provider::Aws, NatGatewayCapabilities { takes_uplink: true, ..NatGatewayCapabilities::default() });
    let fields = comparison.differences.iter().map(|difference| &*difference.field).collect::<Vec<_>>();
    assert_eq!((fields.as_slice(), comparison.refusal.is_some()), (differences, is_refused), "held by {held:?}, declared in {uplink:?}");
    Ok(())
}

#[test]
fn the_first_of_two_requests_alters_what_is_left_to_change() -> Result<(), Box<dyn Error>> {
    let numbering = |held: &[&str]| -> Result<_, Box<dyn Error>> {
        let prefixes = held.iter().map(|range| range.parse::<IpNet>()).collect::<Result<_, _>>()?;
        let found = Observation::new("a", "a", None, true, Subnet { network: "shop".to_owned(), prefixes, ipv6: None, location: None, default: false });
        let wanted = SubnetRequest { network: "shop", prefix: "10.20.1.0/24".parse()?, ipv6: Ipv6Assignment::Access(Ipv6Access::External), location: None };
        Ok(Subnet::compare(&found, &wanted, Provider::Aws, SubnetCapabilities { withdraws_ipv6: true }).differences)
    };
    let leading_out = |held: &[&str]| -> Result<_, Box<dyn Error>> {
        let addresses = held.iter().map(|address| address.parse::<Ipv4Addr>()).collect::<Result<_, _>>()?;
        let gateway = NatGateway { state: State::Stale, size: None, placements: BTreeSet::new(), uplink: None, addresses, timeouts: TimeoutSeconds::default() };
        let (found, any) = (Observation::new("out", "out", None, false, gateway), BTreeSet::new());
        let wanted = NatGatewayRequest { network: "shop", subnet: "a", zone: None, uplink: None, size: None, addresses: &any, timeouts: TimeoutSeconds::default() };
        Ok(NatGateway::compare(&found, &wanted, Provider::Azure, NatGatewayCapabilities { attaches_subnets: true, ..NatGatewayCapabilities::default() }).differences)
    };
    assert_ne!(numbering(&["10.20.1.0/24"])?, numbering(&["10.20.1.0/24", "2001:db8::/64"])?, "a subnet gets its range, then hands out addresses");
    assert_ne!(leading_out(&[])?, leading_out(&["203.0.113.9"])?, "a gateway gets its address, then uses it");
    Ok(())
}
