use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use zirbana_postgres::PostgresError;
use zirbana_postgres::backup::{Inventory, Object};

// --- [FIXTURES] ------------------------------------------------------------------------

fn named(object: fn(String) -> Object, names: &[&str]) -> Vec<Object> { names.iter().map(|&name| object(name.to_owned())).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::whole_with_a_sequence_ahead(json!({"sequences": {"public.behind": [41, false], "public.missing": [3, true], "public.repeats": [9, true]}}), false, Vec::new())]
#[case::what_its_server_decides(
    json!({
        "extensions": {"citext": {"version": "1.7", "definition": "b2"}}, "views": {"audit.daily": {"populated": false}}, "subscriptions": {},
        "relations": {"audit.changes": [41, "-7"], "public.events": [23, "5"], "public.spatial_ref_sys": [8501, "90"]}
    }),
    false,
    [
        named(Object::ExtensionTable, &["public.spatial_ref_sys"]),
        named(Object::Extension, &["citext"]),
        named(Object::MaterializedView, &["audit.daily"]),
        named(Object::Subscription, &["upstream"]),
    ].concat()
)]
#[case::rows_as_many_as_before_with_other_contents(
    json!({
        "large_objects": {"count": 7, "bytes": 6000, "contents": "12"},
        "relations": {"audit.changes": [41, "-7"], "public.events": [23, "6"], "public.spatial_ref_sys": [8500, "89"]}
    }),
    true,
    [vec![Object::LargeObjects], named(Object::Contents, &["public.events"])].concat()
)]
#[case::lost_data(
    json!({
        "large_objects": {"count": 6, "bytes": 5000, "contents": "9"}, "locale": {"collation": "C", "icu_rules": null},
        "sequences": {"public.behind": [39, true], "public.repeats": [8, false], "public.stray": [1, true]},
        "relations": {"audit.changes": [40, "-8"], "public.spatial_ref_sys": [8500, "88"], "public.stray": [0, "0"]}
    }),
    true,
    [
        vec![Object::LargeObjects],
        named(Object::Locale, &["collation"]),
        named(Object::Sequence, &["public.behind", "public.missing", "public.repeats", "public.stray"]),
        named(Object::Table, &["audit.changes", "public.events", "public.stray"]),
    ].concat()
)]
fn a_restore_is_refused_for_lost_data_and_reports_what_its_server_changed(#[case] changes: Value, #[case] is_refused: bool, #[case] objects: Vec<Object>) -> Result<(), Box<dyn core::error::Error>> {
    let source = json!({
        "large_objects": {"count": 7, "bytes": 6000, "contents": "11"}, "locale": {"collation": "en_US", "icu_rules": null},
        "views": {"audit.daily": {"populated": true}}, "subscriptions": {"upstream": {"slot": "slot"}},
        "sequences": {"public.behind": [40, true], "public.missing": [3, true], "public.repeats": [8, true]}, "supplied": ["public.spatial_ref_sys"],
        "relations": {"audit.changes": [41, "-7"], "public.events": [23, "5"], "public.spatial_ref_sys": [8500, "88"]}, "extensions": {"citext": {"version": "1.6", "definition": "a1"}}
    });
    let mut restored = source.clone();
    restored.as_object_mut().zip(changes.as_object()).into_iter().for_each(|(fields, changed)| fields.extend(changed.clone()));
    let (refused, differences) = match Inventory::deserialize(source)?.verify(&Inventory::deserialize(restored)?) {
        Ok(verified) => (false, verified.changed),
        Err(PostgresError::Restore(lost)) => (true, lost.into_iter().collect()),
        Err(other) => return Err(other.into()),
    };
    assert_eq!((refused, differences.into_iter().map(|difference| difference.object).collect::<Vec<_>>()), (is_refused, objects), "verdict and the objects it names");
    Ok(())
}
