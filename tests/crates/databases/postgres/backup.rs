use core::assert_matches;

use serde_json::Value;
use zirbana_postgres::backup::{InventoryDifference, RelationRows, RestoreError, Side, VerifiedRestore};

const CURRENT: &[u8] = br#"{"large_objects":[7,11],"extensions":{"citext":"1.6","plpgsql":"1.0"},"database":{"collation":"en_US","collation_version":null}}
["audit","changes",41]
["audit","shadow",null]
["public","events",23]
"#;

#[test]
fn restore_counts_relations_without_treating_unpopulated_views_as_rows() {
    let restored = br#"{"database":{"collation_version":null,"collation":"en_US"},"extensions":{"plpgsql":"1.0","citext":"1.6"},"large_objects":[7,11]}
["public","events",23]
["audit","changes",41]
["audit","shadow",null]
"#;
    assert_matches!(VerifiedRestore::compare(CURRENT, restored), Ok(VerifiedRestore { relations: 3, rows: 64, large_objects: 7 }));
}

#[test]
fn restore_reports_each_different_catalog_identity_and_row_count() {
    let changed = br#"{"large_objects":[7,12],"extensions":{"citext":"1.7","plpgsql":"1.0"},"database":{"collation":"en_US"}}
["audit","changes",40]
["public","events",24]
"#;
    assert_matches!(
        VerifiedRestore::compare(CURRENT, changed),
        Err(RestoreError::Different(errors)) if matches!(errors.split_first(), (
            InventoryDifference::LargeObjects { expected: [7, 11], actual: [7, 12] },
            [
                InventoryDifference::Setting { setting, expected: Some(Value::Null), actual: None },
                InventoryDifference::Extension { name, expected: Some(former), actual: Some(later) },
                InventoryDifference::Relation { schema: audit, relation: changes, expected: RelationRows::Count(41), actual: RelationRows::Count(40) },
                InventoryDifference::Relation { schema, relation: shadow, expected: RelationRows::Unpopulated, actual: RelationRows::Missing },
                InventoryDifference::Relation { schema: public, relation: events, expected: RelationRows::Count(23), actual: RelationRows::Count(24) },
            ]
        ) if setting == "collation_version" && name == "citext" && former == "1.6" && later == "1.7"
            && audit == "audit" && changes == "changes" && schema == "audit" && shadow == "shadow" && public == "public" && events == "events")
    );
    let malformed = br#"{"large_objects":[7,11],"extensions":{},"database":{}}
["audit","changes",-1]
"#;
    assert_matches!(
        VerifiedRestore::compare(b"\n", malformed),
        Err(RestoreError::Different(errors)) if matches!(errors.split_first(), (
            InventoryDifference::Empty(Side::Source),
            [InventoryDifference::Decode { side: Side::Restored, source }],
        ) if source.inner().is_data())
    );
}

#[test]
fn restore_rejects_a_foreign_inventory_and_repeated_relations_independently() {
    let source = br#"[7,11]
["public","events",23]
"#;
    let restored = [CURRENT, br#"["audit","shadow",41]"#].concat();
    assert_matches!(VerifiedRestore::compare(source, &restored),
        Err(RestoreError::Different(errors)) if matches!(errors.split_first(), (
            InventoryDifference::Decode { side: Side::Source, source: issue },
            [InventoryDifference::Duplicate { side: Side::Restored, schema, relation }]
        ) if issue.inner().is_data() && schema == "audit" && relation == "shadow")
    );
}
