use rstest::rstest;
use serde_json::{Value, json};
use zirbana_postgres::PostgresError;
use zirbana_postgres::backup::Inventory;

// --- [FIXTURES] ------------------------------------------------------------------------

fn inventory(changes: Value) -> Result<Inventory, serde_path_to_error::Error<serde_json::Error>> {
    let mut stated = json!({
        "large_objects": {"count": 7, "pages": 11}, "locale": {"collation": "en_US", "icu_rules": null}, "sequences": {"public.ticket": [40, true]},
        "relations": {"audit.changes": 41, "public.events": 23}, "extensions": {"citext": ["1.6", "a1"]}, "views": {"audit.daily": true}, "subscriptions": {"upstream": "slot"}
    });
    if let (Some(held), Value::Object(given)) = (stated.as_object_mut(), changes) {
        held.extend(given);
    }
    serde_path_to_error::deserialize(stated)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::the_same(json!({}), false, &[])]
#[case::a_row_and_a_table_less(json!({"relations": {"audit.changes": 40}}), true, &["rows of audit.changes", "rows of public.events"])]
#[case::a_table_more(json!({"relations": {"audit.changes": 41, "public.events": 23, "public.stray": 0}}), true, &["rows of public.stray"])]
#[case::a_shorter_large_object(json!({"large_objects": {"count": 7, "pages": 10}}), true, &["large object pages"])]
#[case::another_locale(json!({"locale": {"collation": "C", "icu_rules": null}}), true, &["database setting collation"])]
#[case::a_sequence_ahead(json!({"sequences": {"public.ticket": [41, true]}}), false, &[])]
#[case::a_sequence_behind(json!({"sequences": {"public.ticket": [39, true]}}), true, &["position of sequence public.ticket"])]
#[case::a_sequence_that_repeats_its_value(json!({"sequences": {"public.ticket": [40, false]}}), true, &["position of sequence public.ticket"])]
#[case::no_sequence(json!({"sequences": {}}), true, &["position of sequence public.ticket"])]
#[case::what_its_server_decides(
    json!({"extensions": {"citext": ["1.7", "b2"]}, "views": {"audit.daily": false}, "subscriptions": {}}),
    false,
    &["extension citext", "materialized view audit.daily", "subscription upstream"]
)]
fn a_restore_is_refused_for_lost_data_and_reports_what_its_server_changed(#[case] changes: Value, #[case] is_refused: bool, #[case] objects: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let (refused, differences) = match inventory(json!({}))?.verify(&inventory(changes)?) {
        Ok(verified) => (false, verified.changed),
        Err(PostgresError::Restore(lost)) => (true, lost.into_iter().collect()),
        Err(other) => return Err(other.into()),
    };
    assert_eq!((refused, differences.iter().map(|difference| difference.object.as_str()).collect::<Vec<_>>()), (is_refused, objects.to_vec()));
    Ok(())
}
