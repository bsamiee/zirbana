use core::assert_matches;

use zirbana_postgres::backup::{InventoryDifference, Side, VerifiedRestore};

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
    let differences = VerifiedRestore::compare(CURRENT, changed).err().map(|errors| errors.iter().map(ToString::to_string).collect::<Vec<_>>());
    assert_eq!(
        differences.unwrap_or_default(),
        [
            "restored database setting collation_version holds nothing, and its source null",
            "restored extension citext holds \"1.7\", and its source \"1.6\"",
            "restored large objects holds [7,12], and its source [7,11]",
            "restored rows of audit.changes holds 40, and its source 41",
            "restored rows of audit.shadow holds nothing, and its source null",
            "restored rows of public.events holds 24, and its source 23",
        ]
    );
    let malformed = br#"{"large_objects":[7,11],"extensions":{},"database":{}}
["audit","changes",-1]
"#;
    assert_matches!(
        VerifiedRestore::compare(b"\n", malformed),
        Err(errors) if matches!(errors.split_first(), (
            InventoryDifference::Empty(Side::Source),
            [InventoryDifference::Decode { side: Side::Restored, source }],
        ) if source.inner().is_data())
    );
}
