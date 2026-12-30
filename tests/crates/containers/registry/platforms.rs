use oci_spec::image::{Config, Platform};
use rstest::rstest;
use zirbana_registry::layout::Layer;
use zirbana_registry::platforms::{display, normalized, parse, runs};
use zirbana_registry::{Layout, RegistryError};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::unstated_arm64_is_v8("linux/arm64", "linux/arm64/v8", [true, true])]
#[case::unstated_arm_is_v7("linux/arm", "linux/arm/v7", [true, true])]
#[case::newer_amd64("linux/amd64/v3", "linux/amd64", [true, false])]
#[case::generations_that_each_hold_more("linux/arm64/v9", "linux/arm64/v8.6", [false, false])]
#[case::unordered_variants("linux/ppc64le/power9", "linux/ppc64le/power8", [false, false])]
#[case::architecture("linux/arm64", "linux/amd64", [false, false])]
#[case::system("linux/arm64", "darwin/arm64", [false, false])]
fn a_machine_runs_the_images_of_its_own_variant_and_of_those_below(#[case] machine: &str, #[case] image: &str, #[case] expected: [bool; 2]) {
    let read = |name: &str| parse(name).filter(|platform| display(platform).to_string() == name);
    let both = read(machine).zip(read(image));
    assert_eq!(both.map(|(one, other)| [runs(&one, &other), runs(&other, &one)]), Some(expected));
}

#[test]
fn an_index_that_leaves_the_variant_empty_names_the_base_of_the_architecture() -> Result<(), serde_json::Error> {
    let base = parse("linux/amd64").unwrap_or_default();
    let listed = serde_path_to_error::deserialize::<_, Platform>(serde_json::json!({ "os": "linux", "architecture": "amd64", "variant": "" })).map_err(serde_path_to_error::Error::into_inner)?;
    assert_eq!((runs(&base, &listed), runs(&listed, &base), display(&listed).to_string()), (true, true, "linux/amd64".to_owned()));
    assert_eq!(normalized(listed), base);
    Ok(())
}

#[rstest]
#[case::between_two("linux/amd64/v3", Some("linux/amd64/v2"))]
#[case::lowest("linux/amd64", Some("linux/amd64"))]
#[case::none("linux/arm64", None)]
#[tokio::test]
async fn a_machine_gets_the_highest_variant_it_runs(#[case] machine: &str, #[case] chosen: Option<&str>) -> Result<(), RegistryError> {
    let kinds = ["linux/amd64/v2", "linux/amd64/v4", "linux/amd64"].map(|name| (parse(name).unwrap_or_default(), Config::default(), |_: &mut Layer<'_>| Ok(())));
    let layout = Layout::pack(kinds).await?;
    match (layout.variant(&parse(machine).unwrap_or_default()), chosen) {
        (Err(RegistryError::Platform { available, .. }), None) => assert_eq!(available.len(), 3),
        (offered, chosen) => assert_eq!(Some(display(&offered?.platform).to_string().as_str()), chosen),
    }
    Ok(())
}
