use core::assert_matches;

use zirbana_postgres::PostgresError;
use zirbana_postgres::backup::VerifiedRestore;

// --- [VALUES] --------------------------------------------------------------------------

const CURRENT: &[u8] = br#"{"large_objects":[7,11],"extensions":{"citext":"1.6","plpgsql":"1.0"},"database":{"collation":"en_US","icu_rules":null},"sequences":{}}
["audit","changes",41]
["audit","shadow",null]
["public","events",23]
"#;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn restore_counts_relations_without_treating_unpopulated_views_as_rows() {
    let restored = br#"{"database":{"icu_rules":null,"collation":"en_US"},"sequences":{},"extensions":{"plpgsql":"1.0","citext":"1.6"},"large_objects":[7,11]}
["public","events",23]
["audit","changes",41]
["audit","shadow",null]
"#;
    assert_matches!(VerifiedRestore::compare(CURRENT, restored), Ok(VerifiedRestore { relations: 3, rows: 64, large_objects: 7 }));
}

#[test]
fn restore_reports_each_different_catalog_identity_and_row_count() {
    let changed = br#"{"large_objects":[7,12],"extensions":{"citext":"1.7","plpgsql":"1.0"},"database":{"collation":"en_US"},"sequences":{}}
["audit","changes",40]
["public","events",24]
"#;
    let differences = VerifiedRestore::compare(CURRENT, changed).err().map(|error| error.to_string());
    assert_eq!(
        differences.unwrap_or_default().lines().collect::<Vec<_>>(),
        [
            "restored database setting icu_rules holds nothing, and its source null",
            "restored extension citext holds \"1.7\", and its source \"1.6\"",
            "restored large objects holds [7,12], and its source [7,11]",
            "restored rows of audit.changes holds 40, and its source 41",
            "restored rows of audit.shadow holds nothing, and its source null",
            "restored rows of public.events holds 24, and its source 23",
        ]
    );
    let malformed = br#"{"large_objects":[7,11],"extensions":{},"database":{},"sequences":{}}
["audit","changes",-1]
"#;
    assert_matches!(VerifiedRestore::compare(b"\n", CURRENT), Err(PostgresError::Decode { source, .. }) if source.inner().is_eof());
    assert_matches!(VerifiedRestore::compare(CURRENT, malformed), Err(PostgresError::Decode { source, .. }) if source.inner().is_data());
}
