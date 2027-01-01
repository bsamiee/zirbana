use rstest::rstest;
use serde_json::json;
use zirbana_postgres::PostgresError;
use zirbana_postgres::backup::{Holding, Inventory, Object};

// --- [FIXTURES] ------------------------------------------------------------------------

fn rows(rows: u64, contents: &str, is_supplied: bool) -> Holding { Holding::Rows { rows, contents: contents.to_owned(), is_supplied } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::other_rows(Object::Table("audit".to_owned()), rows(41, "-7", false), rows(41, "-8", false), None)]
#[case::missing_table(Object::Table("event".to_owned()), rows(23, "5", false), Holding::Absent, None)]
#[case::table_that_nobody_captured(Object::Table("stray".to_owned()), Holding::Absent, rows(0, "0", false), None)]
#[case::rows_that_an_extension_supplies(Object::Table("spatial_ref_sys".to_owned()), rows(8_500, "88", true), rows(8_501, "90", true), Some(1))]
#[case::other_version_of_an_extension(Object::Extension("citext".to_owned()), Holding::State(json!("1.6")), Holding::State(json!("1.7")), Some(1))]
#[case::view_without_its_rows(Object::MaterializedView("daily".to_owned()), Holding::State(json!({"populated": true})), Holding::State(json!({"populated": false})), Some(1))]
#[case::subscription_that_stays_behind(Object::Subscription("upstream".to_owned()), Holding::State(json!({"slot": "slot"})), Holding::Absent, Some(1))]
#[case::other_collation(Object::Locale("collation".to_owned()), Holding::State(json!("en_US")), Holding::State(json!("C")), None)]
#[case::sequence_that_went_on(Object::Sequence("invoice".to_owned()), Holding::Position(40, true), Holding::Position(41, false), Some(0))]
#[case::missing_sequence(Object::Sequence("ticket".to_owned()), Holding::Position(3, true), Holding::Absent, None)]
#[case::sequence_before_its_last_number(Object::Sequence("invoice".to_owned()), Holding::Position(40, true), Holding::Position(39, true), None)]
#[case::sequence_that_repeats_its_last_number(Object::Sequence("visit".to_owned()), Holding::Position(8, true), Holding::Position(8, false), None)]
fn a_restore_that_lost_data_is_refused_and_what_its_server_decides_is_reported(
    #[case] object: Object,
    #[case] captured: Holding,
    #[case] restored: Holding,
    #[case] expected: Option<usize>,
) -> Result<(), PostgresError> {
    let [captured, restored] = [captured, restored].map(|holding| Inventory([(object.clone(), holding)].into()));
    let reported = match captured.verify(&restored) {
        Err(PostgresError::Restore(_)) => None,
        verified => Some(verified?.changed.len()),
    };
    assert_eq!(reported, expected, "differences that a restore reports, or none where it is refused: {captured:?}, {restored:?}");
    Ok(())
}
