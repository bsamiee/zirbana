use core::assert_matches;

use rstest::rstest;
use serde_json::Value;
use zirbana_shares::errors::{RelationRows, ShareFailure};
use zirbana_shares::postgres::recovery::Restored;

const LEGACY: &[u8] = br#"[7,11]
["public","events",23]
["audit","changes",41]
"#;

const CURRENT: &[u8] = br#"{"large_objects":[7,11],"extensions":{"citext":"1.6","plpgsql":"1.0"},"database":{"collation":"en_US","collation_version":null}}
["audit","changes",41]
["audit","shadow",null]
["public","events",23]
"#;

#[rstest]
#[case::legacy_source(LEGACY, 2)]
#[case::current_source(CURRENT, 3)]
fn restore_counts_supplied_relations_without_treating_unpopulated_views_as_rows(#[case] source: &[u8], #[case] relations: usize) {
    let restored = br#"{"database":{"collation_version":null,"collation":"en_US"},"extensions":{"plpgsql":"1.0","citext":"1.6"},"large_objects":[7,11]}
["public","events",23]
["audit","changes",41]
["audit","shadow",null]
"#;
    assert_matches!(Restored::compare(source, restored), Ok(Restored { relations: counted, rows: 64, large_objects: 7 }) if counted == relations);
}

#[test]
fn restore_reports_each_different_catalog_identity_and_row_count() {
    let changed = br#"{"large_objects":[7,12],"extensions":{"citext":"1.7","plpgsql":"1.0"},"database":{"collation":"en_US"}}
["audit","changes",40]
["public","events",24]
"#;
    assert_matches!(
        Restored::compare(CURRENT, changed),
        Err(errors) if matches!(errors.split_first(), (
            ShareFailure::RecoveryObjects { expected: [7, 11], actual: [7, 12] },
            [
                ShareFailure::RecoverySetting { setting, expected: Some(Value::Null), actual: None },
                ShareFailure::RecoveryExtension { name, expected: Some(former), actual: Some(later) },
                ShareFailure::RecoveryRelation { schema: audit, relation: changes, expected: RelationRows::Count(41), actual: RelationRows::Count(40) },
                ShareFailure::RecoveryRelation { schema, relation: shadow, expected: RelationRows::Unpopulated, actual: RelationRows::Missing },
                ShareFailure::RecoveryRelation { schema: public, relation: events, expected: RelationRows::Count(23), actual: RelationRows::Count(24) },
            ]
        ) if setting == "collation_version" && name == "citext" && former == "1.6" && later == "1.7"
            && audit == "audit" && changes == "changes" && schema == "audit" && shadow == "shadow" && public == "public" && events == "events")
    );
    assert_matches!(
        Restored::compare(CURRENT, LEGACY),
        Err(errors) if matches!(errors.split_first(), (
            ShareFailure::RecoveryInventory { inventory: "restored catalog" },
            [ShareFailure::RecoveryRelation { schema, relation, expected: RelationRows::Unpopulated, actual: RelationRows::Missing }]
        ) if schema == "audit" && relation == "shadow")
    );
    let malformed = br#"{"large_objects":[7,11],"extensions":{},"database":{}}
["audit","changes",-1]
"#;
    assert_matches!(
        Restored::compare(b"\n", malformed),
        Err(errors) if matches!(errors.split_first(), (
            ShareFailure::RecoveryInventory { inventory: "source" },
            [ShareFailure::RecoveryDecode { inventory: "restored", source }],
        ) if source.inner().is_data())
    );
}

#[test]
fn restore_rejects_missing_legacy_counts_and_repeated_relations_independently() {
    let source = br#"[7,11]
["public","events",null]
"#;
    let restored = [CURRENT, br#"["audit","shadow",41]"#].concat();
    assert_matches!(Restored::compare(source, &restored),
        Err(errors) if matches!(errors.split_first(), (
            ShareFailure::RecoveryDecode { inventory: "source", source: issue },
            [ShareFailure::RecoveryDuplicate { inventory: "restored", schema, relation }]
        ) if issue.inner().is_data() && schema == "audit" && relation == "shadow")
    );
}
