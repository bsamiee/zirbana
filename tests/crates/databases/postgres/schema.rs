use core::{assert_matches, error::Error, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use proptest::collection::{btree_map, btree_set};
use proptest::{prelude::prop_assert_eq, property_test, sample::select, strategy::Strategy};
use zirbana_postgres::databases::{Database, DatabaseRefusal, LiveState, Refusal, SchemaState};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::schema::{Declaration, Desired, read};
use zirbana_postgres::{DatabaseSpec, PostgresError};

use super::fixtures::{database_spec, observed_server, role_names, server_spec, sql_files};

// --- [FIXTURES] ------------------------------------------------------------------------

const NOTES: &str = "notes.md";

type Files = BTreeMap<PathBuf, Vec<u8>>;

fn folder() -> impl Strategy<Value = Files> { btree_map(select(vec!["a.sql", "b.sql", NOTES]).prop_map(PathBuf::from), select(vec!["", "a", "b.sql"]).prop_map(Vec::from), 0..=3) }

fn hazards() -> impl Strategy<Value = BTreeSet<HazardKind>> { btree_set(select(vec![HazardKind::DropColumn, HazardKind::DropType]), 0..=2) }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_digest_changes_with_the_sql_and_with_nothing_else(#[strategy = [folder(), folder()]] folders: [Files; 2], #[strategy = [hazards(), hazards()]] allowances: [BTreeSet<HazardKind>; 2]) {
    let ([files, others], [allowed, other_allowed]) = (&folders, &allowances);
    let (first, second) = (Declaration { files, allowed_hazards: allowed, .. }, Declaration { files: others, allowed_hazards: other_allowed, .. });
    let [sql, other_sql] = folders.each_ref().map(|held| held.iter().filter(|(path, _)| *path != Path::new(NOTES)).collect::<Vec<_>>());
    prop_assert_eq!(first.digest() == second.digest(), sql == other_sql);
}

#[tokio::test]
async fn a_folder_supplies_all_of_its_sql_or_the_failure_that_hides_some() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let held = [("init.sql", "create table x(id int);"), ("nested/late.SQL", "select 1;")];
    for (name, text) in held.into_iter().chain([(".git/hook.sql", "select 2;"), ("README.md", "# Notes")]) {
        let path = root.join(name);
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(path, text)?;
    }
    fs_err::os::unix::fs::symlink("missing", root.join("notes"))?;
    assert_eq!(read(root).await?, sql_files(&held), "SQL beside a repository, notes and a link that leads nowhere");
    assert_matches!(read(&root.join("init.sql")).await, Err(PostgresError::Io(source)) if source.kind() == io::ErrorKind::NotADirectory);
    fs_err::os::unix::fs::symlink("missing", root.join("views.sql"))?;
    assert_matches!(read(root).await, Err(PostgresError::Io(source)) if source.kind() == io::ErrorKind::NotFound, "a declaration whose link leads nowhere");
    Ok(())
}

#[test]
fn a_schema_that_would_be_read_in_part_or_taken_over_is_refused() {
    let [gaining, losing, nested, cased, newer, gone] = ["gaining", "losing", "nested", "cased", "newer", "gone"].map(role_names);
    let [usual, below, upper] = ["init.sql", "archive/init.sql", "init.SQL"].map(|path| sql_files(&[(path, "select 1;")]));
    let declaring = |names, sql| DatabaseSpec { schema: Some(Declaration { files: sql, allowed_hazards: const { &BTreeSet::new() }, .. }.into()), ..database_spec(names) };
    let applied = |names| DatabaseSpec { schema: Some(Desired::Applied("earlier")), ..database_spec(names) };
    let wanted = [declaring(&gaining, &usual), database_spec(&losing), declaring(&nested, &below), declaring(&cased, &upper), applied(&newer), applied(&gone)];
    let held = [("gaining", SchemaState::Unmanaged), ("losing", SchemaState::Applied(String::new())), ("newer", SchemaState::Applied("later".to_owned()))];
    let databases = held.map(|(name, schema)| (name.to_owned(), Database { owner: name.to_owned(), schema, ..Database::default() })).into();
    let (_, refusals) = server_spec(&wanted).plan(&LiveState { databases, ..observed_server(100) }, NonZero::<usize>::MIN);
    let refused = [
        ("gaining", Refusal::SchemaManagement),
        ("losing", Refusal::SchemaManagement),
        ("nested", Refusal::SchemaFile { path: "archive/init.sql".into() }),
        ("cased", Refusal::SchemaFile { path: "init.SQL".into() }),
        ("newer", Refusal::SchemaChanged { expected: "earlier".to_owned(), found: Some("later".to_owned()) }),
        ("gone", Refusal::Absent),
    ];
    assert_eq!(refusals, refused.map(|(database, reason)| DatabaseRefusal { database: database.to_owned(), reason }));
}
