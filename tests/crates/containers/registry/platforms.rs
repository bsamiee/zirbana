use rstest::rstest;
use zirbana_registry::platforms::{display, matches, parse};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::unstated_arm64_is_v8("linux/arm64", "linux/arm64/v8", true)]
#[case::unstated_arm_is_v7("linux/arm", "linux/arm/v7", true)]
#[case::older_arm("linux/arm/v6", "linux/arm", false)]
#[case::newer_amd64("linux/amd64", "linux/amd64/v3", false)]
#[case::architecture("linux/arm64", "linux/amd64", false)]
#[case::system("linux/arm64", "darwin/arm64", false)]
fn an_image_runs_where_its_system_architecture_and_variant_agree(#[case] available: &str, #[case] wanted: &str, #[case] runs: bool) {
    let read = |name: &str| parse(name).filter(|platform| display(platform).to_string() == name);
    let agree = |one: &str, other: &str| Some(matches(&read(one)?, &read(other)?));
    assert_eq!([agree(available, wanted), agree(wanted, available)], [Some(runs); 2]);
}
