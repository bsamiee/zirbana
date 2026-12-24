use core::assert_matches;

use serde_json::{Value, json};
use zirbana_postgres::PostgresError;
use zirbana_postgres::backup::Inventory;

// --- [FIXTURES] ------------------------------------------------------------------------

fn inventory(changes: &Value) -> Result<Inventory, serde_path_to_error::Error<serde_json::Error>> {
    let mut stated = json!({
        "large_objects": {"count": 7, "pages": 11}, "locale": {"collation": "en_US", "icu_rules": null}, "sequences": {"public.ticket": [40, true]},
        "relations": {"audit.changes": 41, "public.events": 23}, "extensions": {"citext": ["1.6", "a1"]}, "views": {"audit.daily": true}, "subscriptions": {}
    });
    stated.as_object_mut().into_iter().zip(changes.as_object()).for_each(|(held, given)| held.extend(given.clone()));
    serde_path_to_error::deserialize(stated)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_restore_reports_what_only_its_server_changed_beside_the_verified_data() -> Result<(), Box<dyn core::error::Error>> {
    let restored = json!({"sequences": {"public.ticket": [41, true]}, "extensions": {"citext": ["1.7", "b2"]}, "views": {"audit.daily": false}});
    let verified = inventory(&json!({"subscriptions": {"upstream": "slot"}}))?.verify(&inventory(&restored)?)?;
    assert_eq!((verified.relations, verified.rows, verified.large_objects), (3, 64, 7));
    let changed = verified.changed.iter().map(ToString::to_string).collect::<Vec<_>>();
    let expected = [
        r#"restored extension citext holds ["1.7","b2"], and its source ["1.6","a1"]"#,
        "restored materialized view audit.daily holds false, and its source true",
        r#"restored subscription upstream holds null, and its source "slot""#,
    ];
    assert_eq!(changed, expected);
    Ok(())
}

#[test]
fn a_restore_that_lost_data_is_refused_with_each_difference() -> Result<(), Box<dyn core::error::Error>> {
    let lost = json!({"large_objects": {"count": 7, "pages": 10}, "locale": {"collation": "C", "icu_rules": null}, "sequences": {"public.ticket": [39, true]}, "relations": {"audit.changes": 40}});
    let outcome = inventory(&json!({}))?.verify(&inventory(&lost)?);
    assert_matches!(&outcome, Err(PostgresError::Restore(differences)) if differences.iter().map(|difference| difference.object.as_str()).eq([
        "large object pages", "database setting collation", "position of sequence public.ticket", "rows of audit.changes", "rows of public.events"
    ]), "{outcome:?}");
    Ok(())
}
