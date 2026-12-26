use core::cmp::Ordering;

use rstest::rstest;
#[cfg(feature = "layout")]
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::platforms::{compare, display, parse};
#[cfg(feature = "layout")]
use zirbana_registry::{Layout, RegistryError};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::unstated_arm64_is_v8("linux/arm64", "linux/arm64/v8", Some(Ordering::Equal))]
#[case::unstated_arm_is_v7("linux/arm", "linux/arm/v7", Some(Ordering::Equal))]
#[case::newer_amd64("linux/amd64/v3", "linux/amd64", Some(Ordering::Greater))]
#[case::next_arm64_generation("linux/arm64/v9", "linux/arm64/v8", Some(Ordering::Greater))]
#[case::generations_that_each_hold_more("linux/arm64/v9", "linux/arm64/v8.6", None)]
#[case::unordered_variants("linux/ppc64le/power9", "linux/ppc64le/power8", None)]
#[case::architecture("linux/arm64", "linux/amd64", None)]
#[case::system("linux/arm64", "darwin/arm64", None)]
fn a_machine_runs_the_images_of_its_own_variant_and_of_those_below(#[case] machine: &str, #[case] image: &str, #[case] order: Option<Ordering>) {
    let read = |name: &str| parse(name).filter(|platform| display(platform).to_string() == name);
    let ordered = |one: &str, other: &str| Some(compare(&read(one)?, &read(other)?));
    assert_eq!([ordered(machine, image), ordered(image, machine)], [Some(order), Some(order.map(Ordering::reverse))]);
}

#[cfg(feature = "layout")]
#[rstest]
#[case::between_two("linux/amd64/v3", Some("linux/amd64/v2"))]
#[case::lowest("linux/amd64", Some("linux/amd64"))]
#[case::none("linux/arm64", None)]
#[tokio::test]
async fn a_machine_gets_the_highest_variant_it_runs(#[case] machine: &str, #[case] chosen: Option<&str>) -> Result<(), RegistryError> {
    let kinds = ["linux/amd64/v2", "linux/amd64/v4", "linux/amd64"].map(|name| (Kind::Image(parse(name).unwrap_or_default(), Box::default()), |_: &mut Layer<'_>| Ok(())));
    let layout = Layout::pack(kinds).await?;
    assert_eq!(layout.variant(&parse(machine).unwrap_or_default()).ok().map(|held| display(&held.platform).to_string()).as_deref(), chosen);
    Ok(())
}
