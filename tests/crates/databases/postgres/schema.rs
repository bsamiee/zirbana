use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use zirbana_postgres::databases::{Database, DatabaseRefusal, SchemaState};
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::schema::definition::{DeclaredSchema, read};
use zirbana_postgres::schema::hazards::{Hazard, HazardKind, SchemaPlan};
use zirbana_postgres::schema::{Comparison, PlanRequest, plan};
use zirbana_postgres::server::LiveState;
use zirbana_postgres::{DatabaseChange, DatabaseSpec, PostgresError};

use super::fixtures::{Programs, files, requested, roles, server, session, spec};

// --- [VALUES] --------------------------------------------------------------------------

const SAMPLE: [(&str, &str); 1] = [("001_init.sql", "create table note (body text);\n")];
const DIGEST: &str = "c8025ef1162aa14157a2ef843fd5fb01b94fdb618ac3c42fde3f9ad09f25b487";
const PORTFOLIO: &str = "portfolio_db";

// --- [FIXTURES] ------------------------------------------------------------------------

fn structured<'request>(roles: &'request RoleNames, schema: &'request BTreeMap<PathBuf, Vec<u8>>) -> DatabaseSpec<'request> {
    DatabaseSpec { schema: Some(DeclaredSchema { files: schema, allowed_hazards: const { &BTreeSet::new() }, .. }), ..requested(roles) }
}

async fn compared((live, desired): (&Value, &Value), plans: &[(&str, Value, Value)], allowed: &[HazardKind]) -> Result<Vec<SchemaPlan>, PostgresError> {
    let answer = |program: &str, arguments: &[String], environment: &[String]| {
        let stated = |word: &str| arguments.iter().any(|argument| argument == word);
        match program {
            "psql" if arguments.iter().any(|argument| argument.starts_with("reserved=")) => {
                let edges = if environment.iter().any(|value| value == "PGHOST=live") { live } else { desired };
                json!({
                    "names":["data", "api", "web"], "tables":{}, "extension_tables":{}, "retained_tables":{},
                    "edges":edges, "reserved":[], "unsupported":[]
                })
                .to_string()
                .into_bytes()
            }
            "pgschema" => {
                let (steps, hazards) = plans.iter().find(|(schema, ..)| stated(schema)).map_or((Value::Null, json!([])), |(_, steps, hazards)| (steps.clone(), hazards.clone()));
                let groups = if steps.is_null() { Value::Null } else { json!([{"steps":steps}]) };
                json!({"groups":groups,"hazards":hazards}).to_string().into_bytes()
            }
            _ => Vec::new(),
        }
    };
    let (programs, password) = (Programs { inventory: Vec::new(), answer }, SecretString::default());
    let request = PlanRequest { owner: "portfolio_db_owner", files: &[], allowed_hazards: &allowed.iter().copied().collect(), reserved_schemas: &[], fence: &password };
    plan(session(&programs, "live", &password), session(&programs, "scratch", &password), request).await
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
    let desired = DatabaseSpec { schema: Some(DeclaredSchema { files: &schema, allowed_hazards: &allow, lock_timeout: Duration::from_millis(250) }), ..requested(&names) };
    let observed = server(14);
    let expected = DatabaseChange::ApplySchema {
        database: PORTFOLIO.to_owned(),
        roles: roles(PORTFOLIO),
        schema: Comparison::Deferred { files: applied.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect(), allowed_hazards: allow.clone() },
        digest: digest.to_owned(),
        lock_timeout: Duration::from_millis(250),
    };
    let got = spec(&[desired]).plan(&observed, NonZero::<usize>::MIN).map_err(|refusals| refusals.first().clone())?;
    assert_eq!(got.changes.last(), Some(&expected), "{entries:?}");
    Ok(())
}

#[test]
fn approval_changes_affect_the_plan_but_only_sql_changes_the_content_receipt() {
    let sql = files(&SAMPLE);
    let declaration = |hazards| DeclaredSchema { files: &sql, allowed_hazards: hazards, .. };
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

#[tokio::test]
async fn the_catalog_releases_consumers_before_drops_and_distinguishes_overloaded_routines() -> Result<(), Box<dyn Error>> {
    let field = json!({"retained":false,"dependent":"api","prerequisite":"data","kind":"type","object":"data.status"});
    let method = json!({"retained":false,"dependent":"web","prerequisite":"data","kind":"routine","object":"data.f","signature":"(text)","view":"web.page"});
    let page = json!({"retained":false,"dependent":"web","prerequisite":"api","kind":"relation","object":"api.listing","view":"web.page"});
    let (live, wanted) = (json!([field, method, page]), json!([method, page]));
    let release = json!([{"type":"view","operation":"alter","path":"api.listing","sql":"CREATE OR REPLACE VIEW listing AS SELECT 1"}]);
    let drop = |parameter| {
        json!([
            {"type":"function","operation":"alter","path":"data.f","sql":format!("DROP FUNCTION IF EXISTS f({parameter});")},
            {"type":"domain","operation":"drop","path":"data.status","sql":"DROP DOMAIN status"}
        ])
    };
    let apply = async |desired: &Value, data| compared((&live, desired), &[("api", release.clone(), json!([])), ("data", data, json!([]))], &[]).await;
    assert_eq!(apply(&wanted, drop("integer")).await?.into_iter().map(|step| step.schema).collect::<Vec<_>>(), ["api", "data"]);
    assert_matches!(apply(&wanted, drop("text")).await, Err(PostgresError::Refused { reason, .. }) if reason == "cannot change data.f while schema web depends on it");
    let reconnected = json!([{"retained":false,"dependent":"api","prerequisite":"data","kind":"relation","object":"data.new_table"}]);
    assert_matches!(apply(&reconnected, drop("integer")).await, Err(PostgresError::Refused { reason, .. }) if reason.ends_with("api, data"));
    Ok(())
}

#[tokio::test]
async fn schema_plans_name_each_hazard_and_refuse_the_ones_not_allowed() -> Result<(), Box<dyn Error>> {
    let none = json!([]);
    let planned = async |steps, hazards, allowed: &[HazardKind]| compared((&none, &none), &[("web", steps, hazards)], allowed).await;
    let steps = json!([
        {"type":"table","operation":"drop","path":"web.old_orders","sql":"DROP TABLE web.old_orders"},
        {"type":"table.column","operation":"alter","path":"web.orders.total","sql":"ALTER TABLE web.orders ALTER COLUMN total TYPE numeric"}
    ]);
    let risks = json!([{"kind":"drop-table","path":"web.old_orders"}, {"kind":"alter-column-type","path":"web.orders.total"}]);
    let expected = [(HazardKind::DropTable, "web.old_orders"), (HazardKind::AlterColumnType, "web.orders.total")].map(|(kind, path)| Hazard { kind, path: path.to_owned() });
    assert_matches!(planned(steps.clone(), risks.clone(), &[]).await, Err(PostgresError::Hazards { hazards, .. }) if hazards.iter().eq(&expected));
    assert_matches!(planned(steps.clone(), risks.clone(), &[HazardKind::DropTable]).await, Err(PostgresError::Hazards { hazards, .. }) if hazards.iter().eq(&expected[1..]));
    let allowed = planned(steps, risks, &[HazardKind::DropTable, HazardKind::AlterColumnType]).await?;
    assert_matches!(&*allowed, [plan] if plan.schema == "web" && plan.hazards().eq(&expected));
    let hidden = json!([{"kind":"drop-type","path":"web.status"}]);
    assert_matches!(planned(json!([]), hidden.clone(), &[]).await, Err(PostgresError::Hazards { hazards, .. }) if hazards.first().path == "web.status");
    assert_eq!(planned(json!([]), hidden, &[HazardKind::DropType]).await?, [], "an allowed hazard with no step leaves nothing to run");
    assert_matches!(planned(json!(17), json!([]), &[]).await, Err(PostgresError::Decode { source, .. }) if source.path().to_string() == "groups[0].steps");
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
    let observed = LiveState { databases: BTreeMap::from([held("legacy_db", SchemaState::Unmanaged), held("leaving_db", SchemaState::Applied(DIGEST.to_owned()))]), ..server(100) };
    let misplaced = |database: &str, path: &str| DatabaseRefusal::SchemaFile { database: database.to_owned(), path: path.into() };
    let expected = [
        DatabaseRefusal::SchemaManagement { database: "legacy_db".to_owned() },
        DatabaseRefusal::SchemaManagement { database: "leaving_db".to_owned() },
        misplaced("nested_db", "archive/2026/schema.sql"),
        misplaced("extension_case_db", "indexes.SQL"),
        misplaced("both_db", "hidden/relations.sQl"),
    ];
    assert_matches!(spec(&wanted).plan(&observed, NonZero::<usize>::MIN), Err(errors) if errors.iter().eq(&expected));
    Ok(())
}
