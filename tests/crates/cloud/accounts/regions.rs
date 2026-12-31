use core::convert::identity;

use rstest::rstest;
use zirbana_accounts::{Location, aws, google};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::no_region_yet("", "us-east-1", None)]
#[case::china("cn-north-1", "cn-northwest-1", Some("cn-north-1.amazonaws.com.cn"))]
fn a_region_stays_in_its_partition(#[case] region: &str, #[case] home: &str, #[case] domain: Option<&str>) {
    assert_eq!((aws::home_region(region).as_str(), aws::regional_domain(region).ok().as_deref()), (home, domain));
}

#[rstest]
#[case::region_of_the_zone(google::located, "europe-west1", true)]
#[case::another_region(google::located, "us-central1", false)]
#[case::zone_that_names_no_region(identity, "us-east-1", true)]
fn a_zone_at_google_keeps_objects_of_other_regions_out(#[case] select: fn(Location) -> Location, #[case] region: &str, #[case] contained: bool) {
    let selected = select(Location { region: None, zone: Some("europe-west1-b".to_owned()) });
    assert_eq!(selected.contains(&Location { region: Some(region.to_owned()), zone: None }), contained);
}
