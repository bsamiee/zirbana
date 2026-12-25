use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_postgres::databases::{ChangeTarget, Database, DatabaseRefusal, SchemaState};
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::schema::changes::{Catalog, Changes, Hazard, HazardKind};
use zirbana_postgres::schema::{Declaration, Desired, read};
use zirbana_postgres::server::LiveState;
use zirbana_postgres::{DatabaseChange, DatabaseSpec, PostgresError};

use super::fixtures::{accepted, files, requested, roles, server, spec};

// --- [VALUES] --------------------------------------------------------------------------

const SAMPLE: [(&str, &str); 1] = [("001_init.sql", "create table note (body text);\n")];
const DIGEST: &str = "c8025ef1162aa14157a2ef843fd5fb01b94fdb618ac3c42fde3f9ad09f25b487";
const PORTFOLIO: &str = "portfolio_db";

// --- [FIXTURES] ------------------------------------------------------------------------

fn structured<'request>(roles: &'request RoleNames, schema: &'request BTreeMap<PathBuf, Vec<u8>>) -> DatabaseSpec<'request> {
    DatabaseSpec { schema: Some(Declaration { files: schema, allowed_hazards: const { &BTreeSet::new() }, .. }.into()), ..requested(roles) }
}

fn compared(live: &Value, desired: &Value, allowed: &[HazardKind]) -> Result<Changes, PostgresError> {
    let catalog = |objects: &Value| serde_path_to_error::deserialize::<_, Catalog>(json!({ "objects": objects, "reserved": [], "unsupported": [] })).map_err(io::Error::other);
    catalog(live)?.changes(&catalog(desired)?, PORTFOLIO, &allowed.iter().copied().collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::sql_files_in_byte_order(
    &[
        ("a.sql", "select 'a';\n"), ("README.md", "# notes\n"), ("9_early.sql", "select 9;\n"),
        ("mysql", "ignored\n"), ("B.sql", "select 'B';\n"), ("10_late.sql", "select 10;\n"),
        ("schema.sql.bak", "ignored\n"),
    ],
    &[("10_late.sql", "select 10;\n"), ("9_early.sql", "select 9;\n"), ("B.sql", "select 'B';\n"), ("a.sql", "select 'a';\n")],
    "951b5467026b3e7a8dcdf8be83b06b47e32fe737d58a5f253bf12844ff1d9863"
)]
#[case::no_sql_file(&[("README.md", "# notes\n")], &[], "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")]
#[tokio::test]
async fn a_schema_directory_supplies_only_sql_to_the_database_and_keeps_its_receipt(
    #[case] entries: &[(&str, &str)],
    #[case] applied: &[(&str, &str)],
    #[case] digest: &str,
) -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    entries.iter().try_for_each(|(path, text)| fs_err::write(directory.path().join(path), text))?;
    let schema = read(directory.path()).await?;
    let allow = BTreeSet::from([HazardKind::DropColumn]);
    let names = roles(PORTFOLIO);
    let desired = DatabaseSpec { schema: Some(Declaration { files: &schema, allowed_hazards: &allow, lock_timeout: Duration::from_millis(250) }.into()), ..requested(&names) };
    let observed = server(14);
    let expected = DatabaseChange::ApplySchema {
        database: PORTFOLIO.to_owned(),
        roles: roles(PORTFOLIO),
        files: applied.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect(),
        allowed_hazards: allow.clone(),
        digest: digest.to_owned(),
        lock_timeout: Duration::from_millis(250),
        compared: None,
    };
    let got = accepted(spec(&[desired]).plan(&observed, NonZero::<usize>::MIN))?;
    assert_eq!(got.changes.last(), Some(&expected), "{entries:?}");
    Ok(())
}

#[test]
fn approval_changes_affect_the_plan_but_only_sql_changes_the_content_receipt() {
    let sql = files(&SAMPLE);
    let declaration = |hazards| Declaration { files: &sql, allowed_hazards: hazards, .. };
    let empty = BTreeSet::new();
    let allowed = BTreeSet::from([HazardKind::DropType, HazardKind::DropColumn]);
    assert_eq!(declaration(&empty).digest(), declaration(&allowed).digest());
    assert_ne!(declaration(&empty).approval_digest(), declaration(&allowed).approval_digest());
}

#[tokio::test]
async fn sql_folders_distinguish_invalid_roots_and_broken_declarations_from_unrelated_links() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let file = root.join("init.sql");
    fs_err::write(&file, "create table x(id int);")?;
    assert_matches!(read(&file).await, Err(PostgresError::Io(source)) if source.kind() == io::ErrorKind::NotADirectory);
    fs_err::os::unix::fs::symlink("missing", root.join("notes"))?;
    assert_eq!(read(root).await?, files(&[("init.sql", "create table x(id int);")]));
    fs_err::os::unix::fs::symlink("missing", root.join("views.sql"))?;
    assert_matches!(read(root).await, Err(PostgresError::Io(source)) if source.kind() == io::ErrorKind::NotFound && source.to_string().contains("views.sql"));
    Ok(())
}

#[test]
fn a_change_releases_its_dependents_and_keeps_the_data_that_depends_on_it() -> Result<(), Box<dyn Error>> {
    let view = |text: &str| json!({"path":"web.page","shape":text,"create":format!("CREATE VIEW page AS {text}"),"drop":"DROP VIEW page","needs":["routine data.f(text)"]});
    let routine = |result: &str| json!({"path":"data.f","shape":result,"create":format!("CREATE FUNCTION f RETURNS {result}"),"alter":format!("REPLACE FUNCTION f RETURNS {result}"),"drop":"DROP ROUTINE f","needs":[]});
    let column = json!({"path":"data.item.code","create":"ADD COLUMN code","drop":"DROP COLUMN code","loses":"drop-column","needs":["routine data.f(text)"]});
    let live = json!({"routine data.f(text)":routine("text"),"view web.page":view("f")});
    let changed = compared(&live, &json!({"routine data.f(text)":routine("int"),"view web.page":view("f")}), &[])?;
    assert_eq!(changed.together, ["DROP VIEW page", "DROP ROUTINE f", "CREATE FUNCTION f RETURNS int", "CREATE VIEW page AS f"]);
    let held = json!({"routine data.f(text)":routine("text"),"column data.item.code":column});
    let refused = compared(&held, &json!({"routine data.f(text)":routine("int"),"column data.item.code":column}), &[HazardKind::DropColumn]);
    assert_matches!(refused, Err(PostgresError::Refused { reason, .. }) if reason == "cannot change data.f while data.item.code depends on it");
    Ok(())
}

#[test]
fn schema_changes_name_each_hazard_and_refuse_the_ones_not_allowed() -> Result<(), Box<dyn Error>> {
    let total = |spelling: &str| json!({"path":"web.orders.total","shape":"","definition":spelling,"create":"","alter":format!("ALTER COLUMN total TYPE {spelling}"),"drop":"DROP COLUMN total","loses":"drop-column","converts":"alter-column-type"});
    let live = json!({"table web.old_orders":{"path":"web.old_orders","create":"CREATE TABLE old_orders ()","drop":"DROP TABLE web.old_orders","loses":"drop-table"},"column web.orders.total":total("integer")});
    let desired = json!({"column web.orders.total":total("numeric")});
    let expected = [(HazardKind::DropTable, "web.old_orders"), (HazardKind::AlterColumnType, "web.orders.total")].map(|(kind, path)| Hazard { kind, path: path.to_owned() });
    assert_matches!(compared(&live, &desired, &[]), Err(PostgresError::Hazards { hazards, .. }) if hazards.iter().eq(&expected));
    assert_matches!(compared(&live, &desired, &[HazardKind::DropTable]), Err(PostgresError::Hazards { hazards, .. }) if hazards.iter().eq(&expected[1..]));
    assert_eq!(compared(&live, &desired, &[HazardKind::DropTable, HazardKind::AlterColumnType])?.together, ["DROP TABLE web.old_orders", "ALTER COLUMN total TYPE numeric"]);
    Ok(())
}

#[tokio::test]
async fn schema_refusals_preserve_each_databases_cause_and_relative_path() -> Result<(), Box<dyn Error>> {
    let [legacy, leaving, nested, cased, both, ready, newer, gone] = ["legacy_db", "leaving_db", "nested_db", "extension_case_db", "both_db", "ready_db", "newer_db", "gone_db"].map(roles);
    let applied = |names| DatabaseSpec { schema: Some(Desired::Applied("earlier")), ..requested(names) };
    let directory = tempfile::tempdir()?;
    let nested_path = directory.path().join("nested/archive/2026");
    let cased_path = directory.path().join("cased");
    let mixed_path = directory.path().join("both/hidden");
    [&nested_path, &cased_path, &mixed_path].into_iter().try_for_each(fs_err::create_dir_all)?;
    [(nested_path.join("schema.sql"), "select 1;"), (cased_path.join("indexes.SQL"), "select 2;"), (mixed_path.join("relations.sQl"), "select 3;")]
        .into_iter()
        .try_for_each(|(path, sql)| fs_err::write(path, sql))?;
    let [legacy_files, nested_files, upper_files, mixed_files] = [files(&SAMPLE), read(&directory.path().join("nested")).await?, read(&cased_path).await?, read(&directory.path().join("both")).await?];
    let wanted = [
        structured(&legacy, &legacy_files),
        requested(&leaving),
        structured(&nested, &nested_files),
        structured(&cased, &upper_files),
        structured(&both, &mixed_files),
        requested(&ready),
        applied(&newer),
        applied(&gone),
    ];
    let held = |name: &str, schema| (name.to_owned(), Database { owner: name.to_owned(), schema, ..Database::default() });
    let observed = LiveState {
        databases: BTreeMap::from([held("legacy_db", SchemaState::Unmanaged), held("leaving_db", SchemaState::Applied(DIGEST.to_owned())), held("newer_db", SchemaState::Applied(DIGEST.to_owned()))]),
        ..server(100)
    };
    let misplaced = |database: &str, path: &str| DatabaseRefusal::SchemaFile { database: database.to_owned(), path: path.into() };
    let expected = [
        DatabaseRefusal::SchemaManagement { database: "legacy_db".to_owned() },
        DatabaseRefusal::SchemaManagement { database: "leaving_db".to_owned() },
        misplaced("nested_db", "archive/2026/schema.sql"),
        misplaced("extension_case_db", "indexes.SQL"),
        misplaced("both_db", "hidden/relations.sQl"),
        DatabaseRefusal::SchemaChanged { database: "newer_db".to_owned(), expected: "earlier".to_owned(), found: Some(DIGEST.to_owned()) },
        DatabaseRefusal::Absent { database: "gone_db".to_owned() },
    ];
    let (plan, refusals) = spec(&wanted).plan(&observed, NonZero::<usize>::MIN);
    let changed = plan.changes.iter().filter_map(|change| if let ChangeTarget::Database(database) = change.target() { Some(database) } else { None }).collect::<BTreeSet<_>>();
    assert_eq!((refusals.as_slice(), changed), (expected.as_slice(), BTreeSet::from(["ready_db"])), "the database beside the refused ones is still planned");
    Ok(())
}
