use core::error::Error;
use core::net::Ipv4Addr;
use std::collections::BTreeSet;

use ipnet::IpNet;
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::{Condition, Observation, Resource};
use zirbana_virtual_networks::resources::{Integrity, NatGateway, NatGatewayCapabilities, NatGatewayRequest, Network, NetworkCapabilities, NetworkRanges, Placement, TimeoutSeconds};
use zirbana_virtual_networks::topology::NetworkSpec;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::one_of_two(NetworkRanges::Declared, &["10.20.0.0/16"], false)]
#[case::one_that_nobody_declares(NetworkRanges::Declared, &["10.40.0.0/16"], true)]
#[case::an_ipv6_range_that_nobody_declares(NetworkRanges::Declared, &["10.20.0.0/16", "10.30.0.0/16", "2001:db8::/56"], true)]
#[case::none_where_it_needs_one(NetworkRanges::Single, &[], false)]
fn a_network_takes_the_ranges_it_lacks_and_loses_none(#[case] ranges: NetworkRanges, #[case] held: &[&str], #[case] is_refused: bool) -> Result<(), Box<dyn Error>> {
    let parsed = |ranges: &[&str]| ranges.iter().map(|range| range.parse()).collect::<Result<BTreeSet<IpNet>, _>>();
    let spec = NetworkSpec { owner: Uuid::from_u128(4), prefixes: parsed(&["10.20.0.0/16", "10.30.0.0/16"])?, .. };
    let found = Observation::new("shop", "shop", None, Condition::Ready, Network { prefixes: parsed(held)?, ..Network::default() });
    let comparison = Network::compare(&found, &&spec, NetworkCapabilities { ranges, ..NetworkCapabilities::default() });
    let fields = comparison.differences.iter().map(|difference| &*difference.field).collect::<Vec<_>>();
    assert_eq!((fields.as_slice(), comparison.refusal.is_some()), (&["prefixes"][..], is_refused));
    Ok(())
}

#[rstest]
#[case::in_no_subnet(Integrity::Intact, None, Some("b"), "uplink", true)]
#[case::in_one_nobody_declares(Integrity::Intact, Some("a"), None, "uplink", true)]
#[case::and_leaves_its_address_to_the_next_one(Integrity::Stale, Some("a"), Some("b"), "integrity", false)]
fn a_nat_gateway_stands(#[case] integrity: Integrity, #[case] held: Option<&str>, #[case] uplink: Option<&str>, #[case] difference: &str, #[case] is_refused: bool) {
    let placement = Placement { network: "shop".to_owned(), subnet: None, default_gateway: false };
    let addresses = BTreeSet::from([Ipv4Addr::new(203, 0, 113, 9)]);
    let gateway = NatGateway { integrity, size: None, placements: BTreeSet::from([placement]), uplink: held.map(str::to_owned), addresses, timeouts: TimeoutSeconds::default() };
    let found = Observation::new("out", "out", None, (integrity == Integrity::Intact).into(), gateway);
    let comparison = NatGateway::compare(&found, &NatGatewayRequest { network: "shop", subnet: "private", uplink, .. }, NatGatewayCapabilities::default());
    let fields = comparison.differences.iter().map(|difference| &*difference.field).collect::<Vec<_>>();
    assert_eq!((fields.as_slice(), comparison.refusal.is_some()), (&[difference][..], is_refused), "held by {held:?}, declared in {uplink:?}");
}
