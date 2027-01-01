use bollard::models::Volume;
use jiff::Timestamp;
use rstest::rstest;
use zirbana::literal;
use zirbana_backup::Selection;
use zirbana_deployment::containers::volumes::versions::Origin;
use zirbana_deployment::state::volumes::StoredVolume;

// --- [VALUES] --------------------------------------------------------------------------

const MADE: Timestamp = Timestamp::constant(7, 0);
const REMADE: Timestamp = Timestamp::constant(8, 0);

// --- [FIXTURES] ------------------------------------------------------------------------

fn made(at: Timestamp) -> Volume { Volume { created_at: Some(at.to_string()), ..Volume::default() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_folder_named_like_a_kind("volumes/dataset", Some(Origin::Folder("volumes/dataset".into())))]
#[case::a_whole_volume("volume:uploads", Some(Origin::Volume { volume: literal!(Id<Volume>, "uploads"), path: "".into() }))]
#[case::a_folder_of_a_volume("volume:uploads/2026-12-29/raw", Some(Origin::Volume { volume: literal!(Id<Volume>, "uploads"), path: "2026-12-29/raw".into() }))]
#[case::the_latest_archive("archive:latest", Some(Origin::Archive(Selection::Latest)))]
#[case::nothing_for_a_misspelled_archive("archive:newest", None)]
fn a_version_comes_from(#[case] text: &str, #[case] want: Option<Origin>) {
    assert_eq!(text.parse().ok(), want, "`{text}`");
}

#[rstest]
#[case::the_recorded_volume(Some(MADE), Some(made(MADE)), true)]
#[case::one_made_again_under_its_name(Some(MADE), Some(made(REMADE)), false)]
#[case::one_without_a_date(Some(MADE), Some(Volume::default()), false)]
#[case::none_after_its_creation(Some(MADE), None, false)]
#[case::one_seen_for_the_first_time(None, Some(made(MADE)), true)]
fn a_volume_is_the_recorded_one_by_its_creation(#[case] created: Option<Timestamp>, #[case] observed: Option<Volume>, #[case] is_recorded: bool) {
    assert_eq!(StoredVolume::in_docker("files".to_owned(), created).mismatch(observed.as_ref()).is_none(), is_recorded);
}
