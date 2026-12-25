use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use proptest::collection::{btree_map, btree_set};
use proptest::prelude::prop_assert_eq;
use proptest::property_test;
use proptest::sample::select;
use proptest::strategy::Strategy;
use zirbana_postgres::databases::{Database, DatabaseRefusal, SchemaState};
use zirbana_postgres::schema::changes::HazardKind;
use zirbana_postgres::schema::{Declaration, Desired, read};
use zirbana_postgres::server::LiveState;
use zirbana_postgres::{DatabaseSpec, PostgresError};

use super::fixtures::{files, requested, roles, server, spec};

// --- [FIXTURES] ------------------------------------------------------------------------

const NOTES: &str = "notes.md";

type Files = BTreeMap<PathBuf, Vec<u8>>;

fn folder() -> impl Strategy<Value = Files> { btree_map(select(vec!["a.sql", "b.sql", NOTES]).prop_map(PathBuf::from), select(vec!["", "a", "b.sql"]).prop_map(Vec::from), 0..=3) }

fn hazards() -> impl Strategy<Value = BTreeSet<HazardKind>> { btree_set(select(vec![HazardKind::DropColumn, HazardKind::DropType]), 0..=2) }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_receipt_changes_with_the_sql_alone_and_an_approval_with_its_hazards_too(
    #[strategy = [folder(), folder()]] folders: [Files; 2],
    #[strategy = [hazards(), hazards()]] allowances: [BTreeSet<HazardKind>; 2],
) {
    let ([files, others], [allowed, other_allowed]) = (&folders, &allowances);
    let (first, second) = (Declaration { files, allowed_hazards: allowed, .. }, Declaration { files: others, allowed_hazards: other_allowed, .. });
    let [sql, other_sql] = folders.each_ref().map(|held| held.iter().filter(|(path, _)| *path != Path::new(NOTES)).collect::<Vec<_>>());
    prop_assert_eq!(first.digest() == second.digest(), sql == other_sql);
    prop_assert_eq!(first.approval_digest() == second.approval_digest(), sql == other_sql && allowed == other_allowed);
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
    assert_eq!(read(root).await?, files(&held), "SQL beside a repository, notes and a link that leads nowhere");
    assert_matches!(read(&root.join("init.sql")).await, Err(PostgresError::Io(source)) if source.kind() == io::ErrorKind::NotADirectory);
    fs_err::os::unix::fs::symlink("missing", root.join("views.sql"))?;
    assert_matches!(read(root).await, Err(PostgresError::Io(source)) if source.kind() == io::ErrorKind::NotFound, "a declaration whose link leads nowhere");
    Ok(())
}

#[test]
fn a_schema_that_would_be_read_in_part_or_taken_over_is_refused() {
    let [gaining, losing, nested, cased, newer, gone] = ["gaining", "losing", "nested", "cased", "newer", "gone"].map(roles);
    let [usual, below, upper] = ["init.sql", "archive/init.sql", "init.SQL"].map(|path| files(&[(path, "select 1;")]));
    let declaring = |names, sql| DatabaseSpec { schema: Some(Declaration { files: sql, allowed_hazards: const { &BTreeSet::new() }, .. }.into()), ..requested(names) };
    let applied = |names| DatabaseSpec { schema: Some(Desired::Applied("earlier")), ..requested(names) };
    let wanted = [declaring(&gaining, &usual), requested(&losing), declaring(&nested, &below), declaring(&cased, &upper), applied(&newer), applied(&gone)];
    let held = [("gaining", SchemaState::Unmanaged), ("losing", SchemaState::Applied(String::new())), ("newer", SchemaState::Applied("later".to_owned()))];
    let databases = held.map(|(name, schema)| (name.to_owned(), Database { owner: name.to_owned(), schema, ..Database::default() })).into();
    let (_, refusals) = spec(&wanted).plan(&LiveState { databases, ..server(100) }, NonZero::<usize>::MIN);
    let managed = |database: &str, gains| DatabaseRefusal::SchemaManagement { database: database.to_owned(), gains };
    let misplaced = |database: &str, path: &str| DatabaseRefusal::SchemaFile { database: database.to_owned(), path: path.into() };
    let changed = DatabaseRefusal::SchemaChanged { database: "newer".to_owned(), expected: "earlier".to_owned(), found: Some("later".to_owned()) };
    assert_eq!(refusals, [managed("gaining", true), managed("losing", false), misplaced("nested", "archive/init.sql"), misplaced("cased", "init.SQL"), changed, DatabaseRefusal::Absent {
        database: "gone".to_owned()
    }]);
}
