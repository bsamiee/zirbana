use rstest::rstest;
use zirbana::reference::{Id, Kind};
use zirbana_accounts_tests::Outcome;
use zirbana_backup::Selection;
use zirbana_deployment::containers::volumes::versions::Origin;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_folder_here("./dataset", |_| Some(Origin::Folder("./dataset".into())))]
#[case::a_folder_named_like_a_kind("volumes/dataset", |_| Some(Origin::Folder("volumes/dataset".into())))]
#[case::a_whole_volume("volume:uploads", |volume| Some(Origin::Volume { volume, path: "".into() }))]
#[case::a_folder_of_a_volume("volume:uploads/2026-12-29/raw", |volume| Some(Origin::Volume { volume, path: "2026-12-29/raw".into() }))]
#[case::the_latest_archive("archive:latest", |_| Some(Origin::Archive(Selection::Latest)))]
#[case::nothing_for_a_misspelled_archive("archive:newest", |_| None)]
fn a_version_comes_from(#[case] text: &str, #[case] want: fn(Id<{ Kind::Volume }>) -> Option<Origin>) -> Outcome {
    assert_eq!(text.parse::<Origin>().ok(), want(Id::parse_name("uploads")?), "`{text}`");
    Ok(())
}
