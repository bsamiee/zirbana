use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use rstest::rstest;
use serde_json::json;
use zirbana_postgres::databases::{Database, DatabaseRefusal, SchemaState};
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::schema::definition::{DeclaredSchema, MisplacedFile, read};
use zirbana_postgres::schema::dependencies::SchemaCatalog;
use zirbana_postgres::schema::hazards::{Hazard, HazardKind, SchemaPlan};
use zirbana_postgres::schema::{Comparison, DefinitionError};
use zirbana_postgres::server::{Capacity, LiveState};
use zirbana_postgres::{DatabaseChange, DatabaseSpec};

use super::fixtures::{CAPACITY, files, requested, roles, server, spec};

// --- [VALUES] --------------------------------------------------------------------------

const SAMPLE: [(&str, &str); 1] = [("001_init.sql", "create table note (body text);\n")];
const DIGEST: &str = "c8025ef1162aa14157a2ef843fd5fb01b94fdb618ac3c42fde3f9ad09f25b487";
const PORTFOLIO: &str = "portfolio_db";

// --- [FIXTURES] ------------------------------------------------------------------------

fn structured<'request>(roles: &'request RoleNames, schema: &'request BTreeMap<PathBuf, Vec<u8>>) -> DatabaseSpec<'request> {
    DatabaseSpec { schema: Some(DeclaredSchema { files: schema, allowed_hazards: const { &BTreeSet::new() } }), ..requested(roles) }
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
    let desired = DatabaseSpec { schema: Some(DeclaredSchema { files: &schema, allowed_hazards: &allow }), ..requested(&names) };
    let observed = server(Capacity { max_connections: 14, ..CAPACITY });
    let expected = DatabaseChange::ApplySchema {
        database: PORTFOLIO.to_owned(),
        roles: roles(PORTFOLIO),
        schema: Comparison::Deferred { files: applied.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect(), allowed_hazards: allow.clone() },
        digest: digest.to_owned(),
    };
    let got = spec(&[desired]).plan(&observed, None, NonZero::<usize>::MIN).map_err(|refusals| refusals.first().clone())?;
    assert_eq!(got.changes.last(), Some(&expected), "{entries:?}");
    Ok(())
}

#[test]
fn approval_changes_affect_the_plan_but_only_sql_changes_the_content_receipt() {
    let sql = files(&SAMPLE);
    let declaration = |hazards| DeclaredSchema { files: &sql, allowed_hazards: hazards };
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
    assert_matches!(read(&file).await, Err(DefinitionError::Io(source)) if source.kind() == io::ErrorKind::NotADirectory);
    fs_err::os::unix::fs::symlink("missing", root.join("notes"))?;
    assert_eq!(read(root).await?, files(&[("init.sql", "create table x(id int);")]));
    fs_err::os::unix::fs::symlink("missing", root.join("views.sql"))?;
    assert_matches!(read(root).await, Err(DefinitionError::Folder { source, .. }) if source.path() == Some(root.join("views.sql").as_path()));
    Ok(())
}

#[test]
fn the_catalog_releases_consumers_before_drops_and_distinguishes_overloaded_routines() -> Result<(), Box<dyn Error>> {
    let catalog = |edges| serde_path_to_error::deserialize::<_, SchemaCatalog>(json!({"names":["data","api","web"],"edges":edges,"reserved":[],"unsupported":[]}));
    let plan = |schema: &str, steps| -> Result<SchemaPlan, Box<dyn Error>> {
        let bytes = serde_json::to_vec(&json!({"source_fingerprint":{"hash":"observed"},"groups":[{"steps":steps}],"hazards":[]}))?;
        SchemaPlan::decode(schema.to_owned(), bytes)?.ok_or_else(|| "expected an executable plan".into())
    };
    let field = json!({"dependent":"api","prerequisite":"data","kind":"type","object":"data.status"});
    let method = json!({"dependent":"web","prerequisite":"data","kind":"routine","object":"data.f","signature":"(text)","view":"web.page"});
    let page = json!({"dependent":"web","prerequisite":"api","kind":"relation","object":"api.listing","view":"web.page"});
    let live = catalog(json!([field, method, page]))?;
    let desired = catalog(json!([method, page]))?;
    let release = plan("api", json!([{"type":"view","operation":"alter","path":"api.listing","sql":"CREATE OR REPLACE VIEW listing AS SELECT 1"}]))?;
    let drop = |parameter| {
        plan(
            "data",
            json!([
                {"type":"function","operation":"alter","path":"data.f","sql":format!("DROP FUNCTION IF EXISTS f({parameter});")},
                {"type":"domain","operation":"drop","path":"data.status","sql":"DROP DOMAIN status"}
            ]),
        )
    };
    let apply = |data| live.order(&desired, PORTFOLIO, [("api", release.clone()), ("data", data)].into(), &BTreeSet::new());
    assert_eq!(apply(drop("integer")?)?.into_iter().map(|step| step.schema).collect::<Vec<_>>(), ["api", "data"]);
    assert_matches!(apply(drop("text")?), Err(DefinitionError::Dependents { dependents, .. }) if dependents.first() == &("data.f".to_owned(), "web".to_owned()));
    let reconnected = catalog(json!([{"dependent":"api","prerequisite":"data","kind":"relation","object":"data.new_table"}]))?;
    let plans = [("api", release), ("data", drop("integer")?)].into();
    assert_matches!(live.order(&reconnected, PORTFOLIO, plans, &BTreeSet::new()), Err(DefinitionError::Cycle { schemas, .. }) if schemas == ["api","data"]);
    Ok(())
}

#[test]
fn native_schema_plan_keeps_executable_bytes_and_identifies_removed_dependencies() -> Result<(), Box<dyn Error>> {
    let schema = "accounting";
    let native = br#"{
        "version":"1.0", "pgschema_version":"2.0.2", "source_fingerprint":{"hash":"before"},
        "groups":[{"steps":[
            {"type":"table","operation":"drop","path":"accounting.old_orders","sql":"DROP TABLE accounting.old_orders"},
            {"type":"table.column","operation":"drop","path":"accounting.orders.old_code","sql":"ALTER TABLE accounting.orders DROP COLUMN old_code"},
            {"type":"table.column","operation":"alter","path":"accounting.orders.total","sql":"ALTER TABLE accounting.orders ALTER COLUMN total TYPE numeric"},
            {"type":"table.index","operation":"drop","path":"accounting.orders_total_idx","sql":"DROP INDEX accounting.orders_total_idx"}
        ]},{"steps":[
            {"type":"materialized_view","operation":"recreate","path":"accounting.monthly","sql":"DROP MATERIALIZED VIEW accounting.monthly"},
            {"type":"sequence","operation":"drop","path":"accounting.legacy_id","sql":"DROP SEQUENCE accounting.legacy_id"},
            {"type":"view","operation":"create","path":"accounting.open_orders","sql":"CREATE VIEW accounting.open_orders AS SELECT total FROM accounting.orders"}
        ]}],
        "hazards":[
            {"kind":"drop-table","path":"accounting.old_orders"},
            {"kind":"alter-column-type","path":"accounting.orders.total"},
            {"kind":"drop-column","path":"accounting.orders.old_code"},
            {"kind":"drop-sequence","path":"accounting.legacy_id"}
        ]
    }"#;
    let plan = SchemaPlan::decode(schema.to_owned(), native.to_vec())?.ok_or("empty executable schema plan")?;
    assert_eq!((plan.schema.as_str(), plan.native(), plan.source_fingerprint()), (schema, native.as_slice(), "before"));
    assert_eq!(plan.removals().collect::<BTreeSet<_>>(), ["accounting.old_orders", "accounting.orders.old_code", "accounting.monthly", "accounting.legacy_id"].into());
    let hazards = plan.hazards().map(|Hazard { kind, path }| (path.as_str(), *kind)).collect::<BTreeMap<_, _>>();
    assert_eq!(
        hazards,
        [
            ("accounting.old_orders", HazardKind::DropTable),
            ("accounting.orders.total", HazardKind::AlterColumnType),
            ("accounting.orders.old_code", HazardKind::DropColumn),
            ("accounting.legacy_id", HazardKind::DropSequence),
        ]
        .into()
    );

    let catalog = serde_path_to_error::deserialize::<_, SchemaCatalog>(json!({"names":["accounting"],"edges":[],"reserved":[],"unsupported":[]}))?;
    for groups in [json!(null), json!([]), json!([{"steps":[]}])] {
        let bytes = serde_json::to_vec(&json!({"source_fingerprint":{"hash":"before"},"groups":groups,"hazards":[{"kind":"drop-type","path":"accounting.status"}]}))?;
        let risk = SchemaPlan::decode(schema.to_owned(), bytes)?.ok_or("lost a hazard without executable steps")?;
        let queue = BTreeMap::from([(schema, risk)]);
        assert_matches!(
            catalog.order(&catalog, PORTFOLIO, queue.clone(), &BTreeSet::new()),
            Err(DefinitionError::Hazards { hazards: denied, .. }) if denied.first().kind == HazardKind::DropType && denied.first().path == "accounting.status"
        );
        assert_eq!(catalog.order(&catalog, PORTFOLIO, queue, &[HazardKind::DropType].into())?, []);
    }
    let no_changes = br#"{"source_fingerprint":{"hash":"before"},"groups":null,"hazards":[]}"#;
    assert!(SchemaPlan::decode(schema.to_owned(), no_changes.to_vec())?.is_none());
    let malformed = br#"{"source_fingerprint":{"hash":"before"},"groups":[{"steps":17}],"hazards":[]}"#;
    assert_matches!(SchemaPlan::decode(schema.to_owned(), malformed.to_vec()), Err(error) if error.path().to_string() == "groups[0].steps");
    Ok(())
}

#[tokio::test]
async fn schema_refusals_preserve_each_databases_cause_and_relative_path() -> Result<(), Box<dyn Error>> {
    let [legacy, leaving, nested, cased, both, ready] = ["legacy_db", "leaving_db", "nested_db", "extension_case_db", "both_db", "ready_db"].map(roles);
    let directory = tempfile::tempdir()?;
    let nested_path = directory.path().join("nested/archive/2026");
    let cased_path = directory.path().join("cased");
    let mixed_path = directory.path().join("both/hidden");
    [&nested_path, &cased_path, &mixed_path].into_iter().try_for_each(fs_err::create_dir_all)?;
    [(nested_path.join("schema.sql"), "select 1;"), (cased_path.join("indexes.SQL"), "select 2;"), (mixed_path.join("relations.sQl"), "select 3;")]
        .into_iter()
        .try_for_each(|(path, sql)| fs_err::write(path, sql))?;
    let [legacy_files, nested_files, upper_files, mixed_files] = [files(&SAMPLE), read(&directory.path().join("nested")).await?, read(&cased_path).await?, read(&directory.path().join("both")).await?];
    let wanted = [structured(&legacy, &legacy_files), requested(&leaving), structured(&nested, &nested_files), structured(&cased, &upper_files), structured(&both, &mixed_files), requested(&ready)];
    let held = |name: &str, schema| (name.to_owned(), Database { owner: name.to_owned(), schema, ..Database::default() });
    let observed = LiveState {
        databases: BTreeMap::from([held("legacy_db", SchemaState::Unmanaged), held("leaving_db", SchemaState::Applied(DIGEST.to_owned()))]),
        ..server(Capacity { max_connections: 100, ..CAPACITY })
    };
    let misplaced = |database: &str, path: &str, problem| DatabaseRefusal::SchemaFile { database: database.to_owned(), path: path.into(), problem };
    let expected = [
        DatabaseRefusal::SchemaManagement { database: "legacy_db".to_owned() },
        DatabaseRefusal::SchemaManagement { database: "leaving_db".to_owned() },
        misplaced("nested_db", "archive/2026/schema.sql", MisplacedFile::Nested),
        misplaced("extension_case_db", "indexes.SQL", MisplacedFile::ExtensionCase),
        misplaced("both_db", "hidden/relations.sQl", MisplacedFile::ExtensionCase),
    ];
    assert_matches!(spec(&wanted).plan(&observed, None, NonZero::<usize>::MIN), Err(errors) if errors.iter().eq(&expected));
    Ok(())
}
