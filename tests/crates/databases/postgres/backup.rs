use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use zirbana_postgres::PostgresError;
use zirbana_postgres::backup::Inventory;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::whole_with_a_sequence_ahead(json!({"sequences": {"public.behind": [40, true], "public.missing": [3, true], "public.repeats": [9, true]}}), false, &[])]
#[case::what_its_server_decides(
    json!({"extensions": {"citext": {"version": "1.7", "definition": "b2"}}, "views": {"audit.daily": {"populated": false}}, "subscriptions": {}}),
    false,
    &["extension citext", "materialized view audit.daily", "subscription upstream"]
)]
#[case::lost_data(
    json!({
        "large_objects": {"count": 7, "bytes": 10}, "locale": {"collation": "C", "icu_rules": null}, "sequences": {"public.behind": [39, true], "public.repeats": [8, false]},
        "relations": {"audit.changes": 40, "public.stray": 0}
    }),
    true,
    &[
        "large object bytes", "database setting collation", "position of sequence public.behind", "position of sequence public.missing", "position of sequence public.repeats",
        "rows of audit.changes", "rows of public.events", "rows of public.stray"
    ]
)]
fn a_restore_is_refused_for_lost_data_and_reports_what_its_server_changed(#[case] changes: Value, #[case] is_refused: bool, #[case] objects: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let source = json!({
        "large_objects": {"count": 7, "bytes": 11}, "locale": {"collation": "en_US", "icu_rules": null}, "views": {"audit.daily": {"populated": true}}, "subscriptions": {"upstream": {"slot": "slot"}},
        "sequences": {"public.behind": [40, true], "public.missing": [3, true], "public.repeats": [8, true]},
        "relations": {"audit.changes": 41, "public.events": 23}, "extensions": {"citext": {"version": "1.6", "definition": "a1"}}
    });
    let mut restored = source.clone();
    restored.as_object_mut().zip(changes.as_object()).into_iter().for_each(|(held, given)| held.extend(given.clone()));
    let (refused, differences) = match Inventory::deserialize(source)?.verify(&Inventory::deserialize(restored)?) {
        Ok(verified) => (false, verified.changed),
        Err(PostgresError::Restore(lost)) => (true, lost.into_iter().collect()),
        Err(other) => return Err(other.into()),
    };
    assert_eq!((refused, differences.iter().map(|difference| difference.object.as_str()).collect::<Vec<_>>()), (is_refused, objects.to_vec()), "verdict and the objects it names");
    Ok(())
}
