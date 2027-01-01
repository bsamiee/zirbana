use core::{assert_matches, error::Error};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use proptest::{collection::btree_map, prelude::prop_assert_eq, property_test, sample::select, strategy::Strategy};
use rstest::rstest;
use zirbana_postgres::PostgresError;
use zirbana_postgres::hazards::{HazardKind, InvalidRenames, Renamed};
use zirbana_postgres::schema::{Declaration, read};

use super::host::{hazards, renames, same};

// --- [VALUES] --------------------------------------------------------------------------

const NOTES: &str = "notes.md";

// --- [FIXTURES] ------------------------------------------------------------------------

fn folder() -> impl Strategy<Value = BTreeMap<PathBuf, Vec<u8>>> {
    btree_map(select(vec!["a.sql", "B.SQL", "nested/a.sql", NOTES]).prop_map(PathBuf::from), select(vec!["", "a", "B.SQL"]).prop_map(Vec::from), 0..=3)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_digest_changes_with_the_sql_and_with_nothing_else(#[strategy = [folder(), folder()]] folders: [BTreeMap<PathBuf, Vec<u8>>; 2]) {
    let ([files, others], allowed) = (&folders, hazards(&[(HazardKind::DropColumn, "public.note.body")]));
    let (first, second) = (Declaration { files, allowed_hazards: &allowed, .. }, Declaration { files: others, allowed_hazards: const { &BTreeSet::new() }, .. });
    let [sql, other_sql] = folders.each_ref().map(|held| held.iter().filter(|(path, _)| *path != Path::new(NOTES)).collect::<Vec<_>>());
    prop_assert_eq!(first.digest() == second.digest(), sql == other_sql);
}

#[rstest]
#[case::chain(
    &[("public.sale.note", same("remark")), ("public.sale.remark", same("entry"))],
    InvalidRenames::Chained { former: "public.sale.note".to_owned(), target: "public.sale.remark".to_owned() }
)]
#[case::swap(&[("public.sale", same("refund")), ("public.refund", same("sale"))], InvalidRenames::Chained { former: "public.refund".to_owned(), target: "public.sale".to_owned() })]
#[case::name_without_a_schema(&[("sale", same("refund"))], InvalidRenames::Unqualified("sale".to_owned()))]
fn renames_that_do_not_lead_to_a_last_name_are_refused(#[case] entries: &[(&str, Renamed)], #[case] refusal: InvalidRenames) {
    assert_eq!(renames(entries), Err(refusal), "{entries:?}");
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
    assert_eq!(read(root).await?, held.map(|(path, text)| (path.into(), text.into())).into(), "SQL beside a repository, notes and a link that leads nowhere");
    assert_matches!(read(&root.join("init.sql")).await, Err(PostgresError::Io(source)) if source.kind() == io::ErrorKind::NotADirectory);
    fs_err::os::unix::fs::symlink("missing", root.join("views.sql"))?;
    assert_matches!(read(root).await, Err(PostgresError::Io(source)) if source.kind() == io::ErrorKind::NotFound, "a declaration whose link leads nowhere");
    Ok(())
}
