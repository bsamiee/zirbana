use rstest::rstest;
use zirbana_volumes::{Export, Host, Locality, Network, Transport, Version};

// --- [FIXTURES] ------------------------------------------------------------------------

fn placed((network, zone): (&str, &str)) -> Export {
    let locality = Locality { network: Some(network.to_owned()), zone: Some(zone.to_owned()) };
    Export { host: Host::Domain("files.example.com".to_owned()), path: "/files".to_owned(), version: Version::V4_1, locality, transport: Transport::Plain { network: Network::Supplier }, .. }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::its_own_zone(&[("shop", "a"), ("shop", "b")], Some(("shop", "b")))]
#[case::another_zone_when_its_own_has_none(&[("shop", "c"), ("shop", "a")], Some(("shop", "c")))]
#[case::its_network_before_its_zone(&[("media", "b"), ("Shop", "a")], Some(("Shop", "a")))]
#[case::nothing_of_another_network(&[("media", "b")], None)]
fn a_machine_in_zone_b_of_the_network_shop_mounts(#[case] exports: &[(&str, &str)], #[case] expected: Option<(&str, &str)>) {
    let client = Locality { network: Some("shop".to_owned()), zone: Some("b".to_owned()) };
    assert_eq!(Export::nearest(exports.iter().copied().map(placed), &client), expected.map(placed), "from {exports:?}");
}
