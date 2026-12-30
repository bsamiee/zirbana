use core::{assert_matches, error::Error};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use proptest::collection::{btree_map, btree_set};
use proptest::{prelude::prop_assert_eq, property_test, sample::select, strategy::Strategy};
use rstest::rstest;
use zirbana_postgres::PostgresError;
use zirbana_postgres::hazards::{Hazard, HazardKind, Renames};
use zirbana_postgres::schema::{Declaration, read};

use super::fixtures::sql_files;

// --- [FIXTURES] ------------------------------------------------------------------------

const NOTES: &str = "notes.md";

type Files = BTreeMap<PathBuf, Vec<u8>>;

fn folder() -> impl Strategy<Value = Files> { btree_map(select(vec!["a.sql", "B.SQL", "nested/a.sql", NOTES]).prop_map(PathBuf::from), select(vec!["", "a", "B.SQL"]).prop_map(Vec::from), 0..=3) }

fn hazards() -> impl Strategy<Value = BTreeSet<Hazard>> {
    btree_set(select(vec!["public.note.body", "public.note.size"]).prop_map(|path| Hazard { kind: HazardKind::DropColumn, path: path.to_owned() }), 0..=2)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_digest_changes_with_the_sql_and_with_nothing_else(#[strategy = [folder(), folder()]] folders: [Files; 2], #[strategy = [hazards(), hazards()]] allowances: [BTreeSet<Hazard>; 2]) {
    let ([files, others], [allowed, other_allowed]) = (&folders, &allowances);
    let (first, second) = (Declaration { files, allowed_hazards: allowed, .. }, Declaration { files: others, allowed_hazards: other_allowed, .. });
    let [sql, other_sql] = folders.each_ref().map(|held| held.iter().filter(|(path, _)| *path != Path::new(NOTES)).collect::<Vec<_>>());
    prop_assert_eq!(first.digest() == second.digest(), sql == other_sql);
}

#[rstest]
#[case::two_former_names_of_one_column(r#"{ "public.sale.note": "entry", "public.sale.remark": "entry" }"#, true)]
#[case::two_former_names_of_one_table(r#"{ "public.customer": "crm.client", "public.account": "crm.client" }"#, true)]
#[case::chain(r#"{ "public.sale.note": "remark", "public.sale.remark": "entry" }"#, false)]
#[case::swap(r#"{ "public.sale": "refund", "public.refund": "sale" }"#, false)]
#[case::name_without_a_schema(r#"{ "sale": "refund" }"#, false)]
fn renames_lead_to_the_last_name(#[case] declared: &str, #[case] is_valid: bool) {
    assert_eq!(serde_path_to_error::deserialize::<_, Renames>(&mut serde_json::Deserializer::from_str(declared)).is_ok(), is_valid, "{declared}");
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
