use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use nonempty_collections::NEVec;
use proptest::collection::{btree_map, btree_set, vec};
use proptest::option;
use proptest::prelude::{Just, ProptestConfig, Strategy as _, any, prop_assert, prop_assert_eq, prop_assert_ne, prop_oneof, proptest};
use proptest::sample::select;
use rand::SeedableRng as _;
use rand::rngs::StdRng;
use rstest::rstest;
use secrecy::ExposeSecret as _;
use zirbana_catalog::Structure;
use zirbana_planner::share::{Bound, Database, Login, Observed, Server, Step, Wanted, planned};
use zirbana_resolver::{ShareKind, resolved};
use zirbana_store::{Asked, Holds, Instance, Record, Share, shared};
use zirbana_types::{By, Field, Folder, Generated, Id, Key, Name, Os, Owner, Refusal, Rule, Subject};

use crate::document::checked;

const CHANGED: By = By::Changed;

const NESTED: By = By::Nested;

const CASED: By = By::Cased;

const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

const SAMPLE: [(&str, &str); 2] = [("001_init.sql", "create table note (body text);\n"), ("002_index.sql", "create index on note (body);\n")];

const FRAMED: &str = "cf6771188c22859103b6aef437396cb729549646533a9bb0e2e5df1efa1ddc29";

const OTHER: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

const ONE: &str = "q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP";

const FREE: u64 = 12_884_901_889;

const ALONE: Bound = Bound { connections: 6, temp: 1_048_576 };

const TWO: &str = "Wn4Bt7Qe2RaK9vXc0LsM6hDy3JpZ8uGf";

const THREE: &str = "e5Tg1NkV8wHq4YbC7zRm0XdL2fAs9PjU";

const FIVE: &str = "m2Xp8Gd5Sj1Wq7Fb4Ln0Vz6Hk3Tr9YcA";

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("refused: {0:?}")]
    Every(NEVec<Refusal>),
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("no instance `postgres` in the record")]
    Missing,
    #[error("the plan applies no folder")]
    Unapplied,
    #[error("a generated folder holds fewer than two files")]
    Unfilled,
}

fn transacted(step: Step) -> Option<(Vec<(PathBuf, Vec<u8>)>, String)> {
    match step {
        Step::Apply { database: _, files, hash } => Some((files, hash)),
        Step::CreateRole { role: _ }
        | Step::ResetPassword { role: _ }
        | Step::EnableLogin { role: _ }
        | Step::Retire { role: _ }
        | Step::CreateDatabase { name: _, owner: _ }
        | Step::Own { database: _, owner: _ }
        | Step::Grant { database: _, owner: _ }
        | Step::Bound { database: _, bound: _ }
        | Step::CreateExtension { database: _, name: _ }
        | Step::Install { database: _, mover: _ }
        | Step::Queue { database: _, row: _ }
        | Step::Use { database: _, role: _ }
        | Step::Send { database: _, role: _ } => None,
    }
}

#[derive(Debug, Clone, Copy)]
struct Ask {
    app: &'static str,
    key: &'static str,
    spelling: &'static str,
    extensions: &'static [&'static str],
    folder: Option<&'static [(&'static str, &'static str)]>,
    replicas: u16,
}

const SHOP: Ask = Ask { app: "shop", key: "db", spelling: "shop_db", extensions: &[], folder: None, replicas: 1 };

const PORTFOLIO: Ask = Ask { app: "portfolio", key: "db", spelling: "portfolio_db", extensions: &["vector"], folder: Some(&SAMPLE), replicas: 1 };

fn owner(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? }) }

fn folder(files: &[(&str, &str)]) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect() }

fn names(of: &[&str]) -> BTreeSet<String> { of.iter().map(|name| (*name).to_owned()).collect() }

fn seen(roles: Vec<(&str, Login)>, database: Option<Database>) -> Observed { Observed { roles: roles.into_iter().map(|(role, login)| (role.to_owned(), login)).collect(), database } }

fn held(owner: &str, comment: Option<&str>, related: bool, extensions: &[&str]) -> Database {
    Database { owner: owner.to_owned(), comment: comment.map(str::to_owned), related, extensions: names(extensions), public: false, granted: true, bound: Some(ALONE), work: None }
}

fn passed(ask: Ask, database: Option<Database>) -> Observed {
    let roles = [Some(ask.spelling.to_owned()), ask.folder.map(|_| format!("{}_owner", ask.spelling))];
    Observed { roles: roles.into_iter().flatten().map(|role| (role, Login::Passed)).collect(), database }
}

fn plan_of(asks: &[Ask], observed: Vec<(&str, Observed)>) -> Result<Result<Vec<Step>, NEVec<Refusal>>, Refusal> { plan_free(asks, observed, FREE) }

fn plan_free(asks: &[Ask], observed: Vec<(&str, Observed)>, free: u64) -> Result<Result<Vec<Step>, NEVec<Refusal>>, Refusal> {
    let owned = asks.iter().map(|ask| Ok((owner(ask.app, ask.key)?, names(ask.extensions), ask.folder.map(folder)))).collect::<Result<Vec<_>, Refusal>>()?;
    let wanted = iter::zip(asks, &owned)
        .map(|(ask, (owner, extensions, files))| Wanted { owner, spelling: ask.spelling, extensions, folder: files.as_ref(), replicas: ask.replicas, work: &[], senders: &[] })
        .collect::<Vec<_>>();
    Ok(planned(&wanted, &Server { free, shares: observed.into_iter().map(|(spelling, seen)| (spelling.to_owned(), seen)).collect() }))
}

fn refused(ask: Ask, by: By) -> Result<Refusal, Refusal> { Ok(Refusal::Unhonored { subject: Subject::Owner(owner(ask.app, ask.key)?), field: Field::Option("structure"), by }) }

fn refused_file(ask: Ask, path: &str, by: By) -> Result<Refusal, Refusal> {
    Ok(Refusal::Unhonored { subject: Subject::Owner(owner(ask.app, ask.key)?), field: Field::Entry(Box::new(("structure", path.to_owned()))), by })
}

fn create_role(role: &str) -> Step { Step::CreateRole { role: role.to_owned() } }

fn reset_password(role: &str) -> Step { Step::ResetPassword { role: role.to_owned() } }

fn enable_login(role: &str) -> Step { Step::EnableLogin { role: role.to_owned() } }

fn retire(role: &str) -> Step { Step::Retire { role: role.to_owned() } }

fn create_database(name: &str, owner: &str) -> Step { Step::CreateDatabase { name: name.to_owned(), owner: owner.to_owned() } }

fn owned(database: &str, owner: &str) -> Step { Step::Own { database: database.to_owned(), owner: owner.to_owned() } }

fn grant(database: &str, owner: &str) -> Step { Step::Grant { database: database.to_owned(), owner: owner.to_owned() } }

fn bound(database: &str, connections: i32, temp: i32) -> Step { Step::Bound { database: database.to_owned(), bound: Bound { connections, temp } } }

fn create_extension(database: &str, name: &str) -> Step { Step::CreateExtension { database: database.to_owned(), name: name.to_owned() } }

fn apply(database: &str, files: &[(&str, &str)], hash: &str) -> Step {
    Step::Apply { database: database.to_owned(), files: files.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect(), hash: hash.to_owned() }
}

#[track_caller]
fn assert_steps(got: &Result<Vec<Step>, NEVec<Refusal>>, want: &[Step], context: &str) {
    let same = matches!(got, Ok(steps) if steps.len() == want.len() && want.iter().all(|step| steps.contains(step)));
    assert!(same, "{context}\n  got:  {got:?}\n  want: {want:?}");
}

#[track_caller]
fn assert_refused(got: &Result<Vec<Step>, NEVec<Refusal>>, want: &[Refusal], context: &str) {
    let same = matches!(got, Err(refusals) if refusals.len().get() == want.len() && want.iter().all(|refusal| refusals.contains(refusal)));
    assert!(same, "{context}\n  got:  {got:?}\n  want: {want:?}");
}

// --- [RESOLVED]

fn document(source: &str, postgres: &str) -> String {
    format!(r#"{{"schema":"<version>","backend":"studio","apps":[{{"id":"app:portfolio","source":{source},"needs":{{"db":{{"postgres":{postgres}}}}}}}]}}"#)
}

fn databases(text: &str) -> Result<Vec<(BTreeSet<String>, Option<Structure>)>, Failure> {
    let resources = resolved(&checked(text)?.map_err(Failure::Every)?, Os::Linux).map_err(Failure::Every)?;
    Ok(resources
        .instances
        .into_iter()
        .flat_map(|instance| instance.shares)
        .filter_map(|share| match share.kind {
            ShareKind::Database { extensions, structure, work: _, senders: _ } => Some((extensions, structure)),
            ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => None,
        })
        .collect())
}

fn components(path: &Path) -> Vec<OsString> { path.components().filter(|part| *part != Component::CurDir).map(|part| part.as_os_str().to_owned()).collect() }

#[rstest]
#[case::node_package_under_the_word_form(r#"{"node":{"folder":"./apps/portfolio"}}"#, r#"{"structure":"./sql"}"#, &["apps", "portfolio", "sql"], &[])]
#[case::python_project_under_the_fields_form(
    r#"{"python":{"folder":"./services/billing"}}"#,
    r#"{"structure":{"folder":"./db/schema","allow":["<hazard>"]}}"#,
    &["services", "billing", "db", "schema"],
    &["<hazard>"]
)]
#[case::rust_crate_beside_its_extensions(r#"{"rust":{"folder":"./crates/api"}}"#, r#"{"extensions":["vector"],"structure":"./migrations"}"#, &["crates", "api", "migrations"], &[])]
#[case::files_of_no_build(r#"{"files":{"folder":"./site"}}"#, r#"{"structure":"sql"}"#, &["site", "sql"], &[])]
#[case::files_built_by_a_node_package(r#"{"files":{"folder":"dist","from":{"node":{"folder":"./apps/docs"}}}}"#, r#"{"structure":"sql"}"#, &["apps", "docs", "sql"], &[])]
#[case::image_from_the_definitions_folder(
    r#"{"image":{"reference":"legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}"#,
    r#"{"structure":"./db/legacy"}"#,
    &["db", "legacy"],
    &[]
)]
#[case::dotnet_project_from_the_definitions_folder(r#"{"dotnet":{"project":"./apps/api/Api.csproj"}}"#, r#"{"structure":"./apps/api/sql"}"#, &["apps", "api", "sql"], &[])]
fn a_structure_folder_resolves_against_its_apps_folder(#[case] source: &str, #[case] postgres: &str, #[case] folder: &[&str], #[case] allow: &[&str]) -> Result<(), Failure> {
    let text = document(source, postgres);
    let got = databases(&text)?.into_iter().map(|(_, structure)| structure.map(|structure| (components(&structure.folder), structure.allow))).collect::<Vec<_>>();
    let want = vec![Some((folder.iter().map(OsString::from).collect::<Vec<_>>(), allow.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>()))];
    assert_eq!(got, want, "{text}");
    Ok(())
}

#[test]
fn a_structure_folder_an_apps_folder_takes_outside_is_refused() -> Result<(), Failure> {
    let text = document(r#"{"node":{"folder":"../outside"}}"#, r#"{"structure":"./sql"}"#);
    let got = resolved(&checked(&text)?.map_err(Failure::Every)?, Os::Linux).map(|_| ());
    assert_eq!(got, Err(NEVec::new(Refusal::Value { rule: Rule::Folder, found: "../outside/./sql".to_owned() })), "{text}");
    Ok(())
}

#[rstest]
#[case::its_own_name("sql")]
#[case::from_here("./sql")]
#[case::folders_down_through_here("db/./schema/v1")]
fn a_folder_inside_its_apps_folder_is_kept(#[case] folder: &str) -> Result<(), Refusal> {
    assert_eq!(Folder::try_from(PathBuf::from(folder))?.as_os_str(), folder, "{folder}");
    Ok(())
}

#[rstest]
#[case::from_the_root("/srv/sql")]
#[case::above_its_app("../sql")]
#[case::parent_alone("..")]
#[case::through_a_parent_inside("sql/../schema")]
fn a_folder_outside_its_apps_folder_is_refused_as_written(#[case] folder: &str) {
    assert_eq!(Folder::try_from(PathBuf::from(folder)), Err(Refusal::Value { rule: Rule::Folder, found: folder.to_owned() }), "{folder}");
}

#[test]
fn a_request_stating_no_structure_resolves_to_none_beside_its_extensions() -> Result<(), Failure> {
    let text = document(r#"{"node":{"folder":"./apps/portfolio"}}"#, r#"{"extensions":["vector","pg_trgm"]}"#);
    let got = databases(&text)?.into_iter().map(|(extensions, structure)| (extensions, structure.is_none())).collect::<Vec<_>>();
    assert_eq!(got, vec![(names(&["pg_trgm", "vector"]), true)], "{text}");
    Ok(())
}

// --- [FOLDER]

#[rstest]
#[case::byte_order_and_not_number_or_case_order(
    &[("9_early.sql", "select 9;\n"), ("10_late.sql", "select 10;\n"), ("a.sql", "select 'a';\n"), ("B.sql", "select 'B';\n"), ("001_init.sql", "select 1;\n")],
    &[("001_init.sql", "select 1;\n"), ("10_late.sql", "select 10;\n"), ("9_early.sql", "select 9;\n"), ("B.sql", "select 'B';\n"), ("a.sql", "select 'a';\n")]
)]
#[case::other_files_and_a_subfolder_of_none(
    &[("001_init.sql", "create table note (body text);\n"), ("README.md", "# notes\n"), ("002.sql.bak", "drop table note;\n"), ("docs/plan.md", "later\n")],
    &[("001_init.sql", "create table note (body text);\n")]
)]
#[case::a_folder_of_no_sql_file(&[("README.md", "# notes\n")], &[])]
fn a_folder_applies_its_sql_files_in_byte_order_of_names(#[case] files: &'static [(&'static str, &'static str)], #[case] applied: &[(&str, &str)]) -> Result<(), Refusal> {
    let ask = Ask { folder: Some(files), ..PORTFOLIO };
    let got = plan_of(&[ask], vec![(ask.spelling, passed(ask, Some(held("portfolio_db_owner", None, false, &["vector"]))))])?;
    let got = got.map(|steps| steps.into_iter().filter_map(transacted).map(|(ran, _)| ran).collect::<Vec<_>>());
    let want = applied.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect::<Vec<_>>();
    assert_eq!(got, Ok(vec![want]), "one transaction over {files:?}");
    Ok(())
}

#[rstest]
#[case::no_sql_file(&[("README.md", "# notes\n")], EMPTY)]
#[case::the_sample(&SAMPLE, FRAMED)]
#[case::the_sample_beside_a_readme(
    &[("002_index.sql", "create index on note (body);\n"), ("README.md", "# notes\n"), ("001_init.sql", "create table note (body text);\n")],
    FRAMED
)]
fn a_folder_hashes_its_sql_files_by_name_and_bytes(#[case] files: &'static [(&'static str, &'static str)], #[case] hash: &str) -> Result<(), Refusal> {
    let ask = Ask { folder: Some(files), ..PORTFOLIO };
    let got = plan_of(&[ask], vec![])?;
    let got = got.map(|steps| steps.into_iter().filter_map(transacted).map(|(_, written)| written).collect::<Vec<_>>());
    assert_eq!(got, Ok(vec![hash.to_owned()]), "the comment over {files:?}");
    Ok(())
}

#[test]
fn a_file_holding_the_next_files_name_hashes_apart_from_the_two_files() -> Result<(), Refusal> {
    let hash = |files: &'static [(&'static str, &'static str)]| -> Result<Vec<String>, Refusal> {
        let ask = Ask { folder: Some(files), ..PORTFOLIO };
        let steps = plan_of(&[ask], vec![])?.unwrap_or_default();
        Ok(steps.into_iter().filter_map(transacted).map(|(_, written)| written).collect())
    };
    let (one, two) = (hash(&[("a.sql", "select 1;b.sqlselect 2;")])?, hash(&[("a.sql", "select 1;"), ("b.sql", "select 2;")])?);
    assert!(one.len() == 1 && two.len() == 1 && one != two, "one hash each, apart: {one:?} and {two:?}");
    Ok(())
}

#[rstest]
#[case::one_deep_over_a_fresh_database(&[("001_init.sql", "select 1;\n"), ("old/000_seed.sql", "select 0;\n")], None, "old/000_seed.sql", NESTED)]
#[case::two_deep_over_a_fresh_database(&[("001_init.sql", "select 1;\n"), ("archive/2026/000_seed.sql", "select 0;\n")], None, "archive/2026/000_seed.sql", NESTED)]
#[case::one_deep_beside_no_other_file_over_a_matching_database(&[("old/000_seed.sql", "select 0;\n")], Some(EMPTY), "old/000_seed.sql", NESTED)]
#[case::upper_case_beside_a_lower_case_file(&[("001_init.sql", "select 1;\n"), ("002_index.SQL", "select 2;\n")], None, "002_index.SQL", CASED)]
#[case::mixed_case_alone_over_a_matching_database(&[("001_init.Sql", "select 1;\n")], Some(EMPTY), "001_init.Sql", CASED)]
#[case::mixed_case_inside_a_subfolder(&[("001_init.sql", "select 1;\n"), ("old/000_seed.sQL", "select 0;\n")], None, "old/000_seed.sQL", CASED)]
fn a_sql_file_no_transaction_runs_is_refused_by_its_path(
    #[case] files: &'static [(&'static str, &'static str)],
    #[case] comment: Option<&str>,
    #[case] path: &str,
    #[case] by: By,
) -> Result<(), Refusal> {
    let ask = Ask { folder: Some(files), ..PORTFOLIO };
    let got = plan_of(&[ask], vec![(ask.spelling, seen(vec![], comment.map(|comment| held("portfolio_db_owner", Some(comment), true, &["vector"]))))])?;
    assert_refused(&got, &[refused_file(ask, path, by)?], &format!("{files:?}"));
    Ok(())
}

// --- [DATABASE]

#[rstest]
#[case::structured_database_missing(
    PORTFOLIO,
    None,
    vec![
        create_database("portfolio_db", "portfolio_db_owner"),
        grant("portfolio_db", "portfolio_db_owner"),
        bound("portfolio_db", 6, 1_048_576),
        create_extension("portfolio_db", "vector"),
        apply("portfolio_db", &SAMPLE, FRAMED)
    ]
)]
#[case::empty_database_with_no_comment_and_no_relation(
    PORTFOLIO,
    Some(held("portfolio_db_owner", None, false, &[])),
    vec![create_extension("portfolio_db", "vector"), apply("portfolio_db", &SAMPLE, FRAMED)]
)]
#[case::empty_database_holding_its_extension(PORTFOLIO, Some(held("portfolio_db_owner", None, false, &["vector"])), vec![apply("portfolio_db", &SAMPLE, FRAMED)])]
#[case::matching_comment_over_relations(PORTFOLIO, Some(held("portfolio_db_owner", Some(FRAMED), true, &["vector"])), vec![])]
#[case::matching_comment_over_no_relation(PORTFOLIO, Some(held("portfolio_db_owner", Some(FRAMED), false, &["vector"])), vec![])]
#[case::matching_comment_lacking_an_extension_asked_since(PORTFOLIO, Some(held("portfolio_db_owner", Some(FRAMED), true, &[])), vec![create_extension("portfolio_db", "vector")])]
#[case::matching_comment_holding_an_extension_no_longer_asked(PORTFOLIO, Some(held("portfolio_db_owner", Some(FRAMED), true, &["vector", "pg_trgm"])), vec![])]
#[case::unstructured_database_missing(SHOP, None, vec![create_database("shop_db", "shop_db"), grant("shop_db", "shop_db"), bound("shop_db", 6, 1_048_576)])]
#[case::unstructured_database_holding_relations(SHOP, Some(held("shop_db", None, true, &[])), vec![])]
#[case::unstructured_database_holding_none(SHOP, Some(held("shop_db", None, false, &[])), vec![])]
#[case::unstructured_database_holding_relations_under_its_former_migrator(SHOP, Some(held("shop_db_owner", None, true, &[])), vec![])]
#[case::fresh_database_of_its_runtime_role_gaining_structure(
    PORTFOLIO,
    Some(Database { owner: "portfolio_db".to_owned(), comment: None, related: false, extensions: BTreeSet::new(), public: false, granted: false, bound: Some(ALONE), work: None }),
    vec![owned("portfolio_db", "portfolio_db_owner"), grant("portfolio_db", "portfolio_db_owner"), create_extension("portfolio_db", "vector"), apply("portfolio_db", &SAMPLE, FRAMED)]
)]
#[case::fresh_database_of_its_migrator_losing_structure(SHOP, Some(held("shop_db_owner", None, false, &[])), vec![owned("shop_db", "shop_db")])]
#[case::structured_runtime_role_lacking_its_grants(
    PORTFOLIO,
    Some(Database {
        owner: "portfolio_db_owner".to_owned(),
        comment: Some(FRAMED.to_owned()),
        related: true,
        extensions: names(&["vector"]),
        public: false,
        granted: false,
        bound: Some(ALONE),
        work: None,
    }),
    vec![grant("portfolio_db", "portfolio_db_owner")]
)]
#[case::public_holding_a_privilege_on_a_structured_database(
    PORTFOLIO,
    Some(Database {
        owner: "portfolio_db_owner".to_owned(),
        comment: Some(FRAMED.to_owned()),
        related: true,
        extensions: names(&["vector"]),
        public: true,
        granted: true,
        bound: Some(ALONE),
        work: None,
    }),
    vec![grant("portfolio_db", "portfolio_db_owner")]
)]
#[case::public_holding_a_privilege_on_an_unstructured_database(
    SHOP,
    Some(Database { owner: "shop_db".to_owned(), comment: None, related: true, extensions: BTreeSet::new(), public: true, granted: false, bound: Some(ALONE), work: None }),
    vec![grant("shop_db", "shop_db")]
)]
#[case::unstructured_database_whose_runtime_role_holds_no_migrators_grants(
    SHOP,
    Some(Database { owner: "shop_db".to_owned(), comment: None, related: true, extensions: BTreeSet::new(), public: false, granted: false, bound: Some(ALONE), work: None }),
    vec![]
)]
#[case::extensions_in_byte_order(
    Ask { extensions: &["vector", "hstore", "pg_trgm"], ..SHOP },
    None,
    vec![
        create_database("shop_db", "shop_db"),
        grant("shop_db", "shop_db"),
        bound("shop_db", 6, 1_048_576),
        create_extension("shop_db", "hstore"),
        create_extension("shop_db", "pg_trgm"),
        create_extension("shop_db", "vector")
    ]
)]
fn a_share_takes_what_its_database_lacks(#[case] ask: Ask, #[case] database: Option<Database>, #[case] want: Vec<Step>) -> Result<(), Refusal> {
    let context = format!("`{}` over {database:?}", ask.spelling);
    let got = plan_of(&[ask], vec![(ask.spelling, passed(ask, database))])?;
    assert_eq!(got, Ok(want), "{context}");
    Ok(())
}

#[rstest]
#[case::other_comment_over_no_relation(PORTFOLIO, Some(held("portfolio_db_owner", Some(OTHER), false, &["vector"])))]
#[case::other_comment_over_relations(PORTFOLIO, Some(held("portfolio_db_owner", Some(OTHER), true, &["vector"])))]
#[case::no_comment_over_relations(PORTFOLIO, Some(held("portfolio_db_owner", None, true, &["vector"])))]
#[case::structure_dropped_while_its_comment_stays(Ask { app: "portfolio", key: "db", spelling: "portfolio_db", ..SHOP }, Some(held("portfolio_db_owner", Some(FRAMED), true, &[])))]
fn a_folder_changed_over_its_database_is_refused_by_its_owner(#[case] ask: Ask, #[case] database: Option<Database>) -> Result<(), Refusal> {
    let context = format!("`{}` over {database:?}", ask.spelling);
    let got = plan_of(&[ask], vec![(ask.spelling, passed(ask, database))])?;
    assert_refused(&got, &[refused(ask, CHANGED)?], &context);
    Ok(())
}

// --- [ROLES]

#[rstest]
#[case::role_missing(SHOP, vec![], vec![create_role("shop_db")])]
#[case::role_logging_in(SHOP, vec![("shop_db", Login::Passed)], vec![])]
#[case::password_refused(SHOP, vec![("shop_db", Login::Refused)], vec![reset_password("shop_db")])]
#[case::retired_and_asked_again(SHOP, vec![("shop_db", Login::Retired)], vec![enable_login("shop_db")])]
#[case::migrator_refused_beside_a_runtime_role_logging_in(PORTFOLIO, vec![("portfolio_db", Login::Passed), ("portfolio_db_owner", Login::Refused)], vec![reset_password("portfolio_db_owner")])]
#[case::runtime_role_retired_and_migrator_missing(PORTFOLIO, vec![("portfolio_db", Login::Retired)], vec![enable_login("portfolio_db"), create_role("portfolio_db_owner")])]
#[case::migrator_no_structure_wants_logging_in(SHOP, vec![("shop_db", Login::Passed), ("shop_db_owner", Login::Passed)], vec![retire("shop_db_owner")])]
#[case::migrator_no_structure_wants_refused(SHOP, vec![("shop_db", Login::Passed), ("shop_db_owner", Login::Refused)], vec![retire("shop_db_owner")])]
#[case::migrator_no_structure_wants_retired(SHOP, vec![("shop_db", Login::Passed), ("shop_db_owner", Login::Retired)], vec![])]
fn a_role_takes_what_its_login_lacks(#[case] ask: Ask, #[case] roles: Vec<(&str, Login)>, #[case] want: Vec<Step>) -> Result<(), Refusal> {
    let database = if ask.folder.is_some() { Some(held("portfolio_db_owner", Some(FRAMED), true, &["vector"])) } else { Some(held("shop_db", None, true, &[])) };
    let context = format!("`{}` holding {roles:?}", ask.spelling);
    let got = plan_of(&[ask], vec![(ask.spelling, seen(roles, database))])?;
    assert_eq!(got, Ok(want), "{context}");
    Ok(())
}

#[rstest]
#[case::spelling_absent(vec![])]
#[case::spelling_holding_nothing(vec![("portfolio_db", Observed::default())])]
fn a_share_of_which_nothing_is_observed_takes_every_step_in_order(#[case] observed: Vec<(&str, Observed)>) -> Result<(), Refusal> {
    let got = plan_of(&[PORTFOLIO], observed)?;
    let want = vec![
        create_role("portfolio_db"),
        create_role("portfolio_db_owner"),
        create_database("portfolio_db", "portfolio_db_owner"),
        grant("portfolio_db", "portfolio_db_owner"),
        bound("portfolio_db", 6, 1_048_576),
        create_extension("portfolio_db", "vector"),
        apply("portfolio_db", &SAMPLE, FRAMED),
    ];
    assert_eq!(got, Ok(want), "a fresh structured share");
    Ok(())
}

// --- [BOUNDS]

#[rstest]
#[case::none_held(None, FREE, vec![bound("shop_db", 6, 1_048_576)])]
#[case::another_limit_held(Some(Bound { connections: 4, ..ALONE }), FREE, vec![bound("shop_db", 6, 1_048_576)])]
#[case::a_larger_temporary_limit_held(Some(Bound { temp: 2_097_152, ..ALONE }), FREE, vec![bound("shop_db", 6, 1_048_576)])]
#[case::its_own_held(Some(ALONE), FREE, vec![])]
#[case::its_own_held_over_4_kib_more_free(Some(ALONE), FREE + 4096, vec![])]
#[case::its_own_held_over_a_volume_nearly_twice_as_free(Some(ALONE), 2 * FREE - 2, vec![])]
#[case::its_own_held_over_half_the_free_volume(Some(ALONE), 6_442_450_945, vec![bound("shop_db", 6, 524_288)])]
#[case::its_own_held_over_twice_the_free_volume(Some(ALONE), 2 * FREE, vec![bound("shop_db", 6, 2_097_152)])]
#[case::a_volume_of_one_free_byte(Some(ALONE), 1, vec![bound("shop_db", 6, 0)])]
#[case::a_volume_past_what_temp_file_limit_holds(Some(ALONE), u64::MAX, vec![bound("shop_db", 6, 1_073_741_824)])]
fn a_runtime_role_takes_the_bound_its_replicas_and_the_free_volume_give(#[case] held_bound: Option<Bound>, #[case] free: u64, #[case] want: Vec<Step>) -> Result<(), Refusal> {
    let database = Database { bound: held_bound, ..held("shop_db", None, true, &[]) };
    let got = plan_free(&[SHOP], vec![("shop_db", passed(SHOP, Some(database)))], free)?;
    assert_eq!(got, Ok(want), "`shop_db` holding {held_bound:?} over {free} bytes free");
    Ok(())
}

#[rstest]
#[case::one_share_beside_a_retired_one(&[SHOP], vec![bound("shop_db", 6, 1_048_576)])]
#[case::replicas_of_each_share(&[Ask { replicas: 3, ..SHOP }, Ask { app: "blog", spelling: "blog_db", replicas: 0, ..SHOP }], vec![bound("shop_db", 14, 262_144), bound("blog_db", 2, 262_144)])]
#[case::the_most_replicas_one_share_holds(&[Ask { replicas: u16::MAX, ..SHOP }], vec![bound("shop_db", 262_142, 16)])]
fn every_asked_runtime_role_shares_half_the_free_volume(#[case] asks: &[Ask], #[case] want: Vec<Step>) -> Result<(), Refusal> {
    let observed = asks.iter().map(|ask| (ask.spelling, passed(*ask, Some(Database { bound: None, ..held(ask.spelling, None, true, &[]) }))));
    let with_retired = iter::chain(observed, [("old_db", seen(vec![("old_db", Login::Retired)], Some(held("old_db", None, true, &[]))))]).collect();
    let got = plan_of(asks, with_retired)?;
    assert_steps(&got, &want, &format!("{asks:?} beside a retired `old_db`"));
    Ok(())
}

// --- [RETIRED]

#[rstest]
#[case::logging_in(vec![("old_db", Login::Passed)], &[retire("old_db")])]
#[case::refused_on_its_password(vec![("old_db", Login::Refused)], &[retire("old_db")])]
#[case::already_retired(vec![("old_db", Login::Retired)], &[])]
#[case::missing(vec![], &[])]
#[case::structured_with_its_migrator_retired(vec![("old_db", Login::Passed), ("old_db_owner", Login::Retired)], &[retire("old_db")])]
#[case::structured_with_both_logging_in(vec![("old_db", Login::Passed), ("old_db_owner", Login::Passed)], &[retire("old_db"), retire("old_db_owner")])]
fn a_share_no_request_asks_is_retired_and_keeps_its_database(#[case] roles: Vec<(&str, Login)>, #[case] want: &[Step]) -> Result<(), Refusal> {
    let context = format!("`old_db` holding {roles:?}");
    let got = plan_of(&[], vec![("old_db", seen(roles, Some(held("old_db_owner", Some(FRAMED), true, &["vector"]))))])?;
    assert_steps(&got, want, &context);
    Ok(())
}

#[test]
fn shares_asked_and_retired_plan_together() -> Result<(), Refusal> {
    let fresh = Ask { app: "blog", key: "db", spelling: "blog_db", ..SHOP };
    let got = plan_of(
        &[SHOP, PORTFOLIO, fresh],
        vec![
            ("shop_db", seen(vec![("shop_db", Login::Retired)], Some(held("shop_db", None, true, &[])))),
            ("portfolio_db", seen(vec![("portfolio_db", Login::Passed), ("portfolio_db_owner", Login::Passed)], Some(held("portfolio_db_owner", Some(FRAMED), true, &["vector"])))),
            ("old_db", seen(vec![("old_db", Login::Passed)], Some(held("old_db", None, true, &[])))),
        ],
    )?;
    let bounded = [bound("shop_db", 6, 262_144), bound("portfolio_db", 6, 262_144), bound("blog_db", 6, 262_144)];
    let want = iter::chain([enable_login("shop_db"), retire("old_db"), create_role("blog_db"), create_database("blog_db", "blog_db"), grant("blog_db", "blog_db")], bounded).collect::<Vec<_>>();
    assert_steps(&got, &want, "four shares of one instance");
    Ok(())
}

// --- [REFUSED]

#[test]
fn every_refused_folder_of_an_instance_is_reported_together() -> Result<(), Refusal> {
    let (changed, related, nested) = (
        Ask { app: "a", key: "db", spelling: "a_db", ..PORTFOLIO },
        Ask { app: "b", key: "db", spelling: "b_db", ..PORTFOLIO },
        Ask { app: "c", key: "db", spelling: "c_db", folder: Some(&[("old/001.sql", "select 1;\n")]), ..PORTFOLIO },
    );
    let got = plan_of(
        &[changed, SHOP, related, nested],
        vec![
            ("a_db", passed(changed, Some(held("a_db_owner", Some(OTHER), true, &["vector"])))),
            ("b_db", passed(related, Some(held("b_db_owner", None, true, &["vector"])))),
            ("c_db", passed(nested, None)),
        ],
    )?;
    assert_refused(&got, &[refused(changed, CHANGED)?, refused(related, CHANGED)?, refused_file(nested, "old/001.sql", NESTED)?], "three refused folders beside `shop_db`");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_folder_hash_follows_its_sql_files_by_name_and_bytes(
        files in btree_map("[a-z0-9_]{1,6}", vec(any::<u8>(), 1..24), 2..=4),
        other in vec(any::<u8>(), 0..24),
        flipped in 1..=u8::MAX,
    ) {
        let (owner, extensions) = (owner("portfolio", "db")?, BTreeSet::new());
        let hashed = |stated: &BTreeMap<String, Vec<u8>>| -> Result<String, Failure> {
            let folder = stated.iter().map(|(path, bytes)| (PathBuf::from(path), bytes.clone())).collect::<BTreeMap<_, _>>();
            let wanted = Wanted { owner: &owner, spelling: "portfolio_db", extensions: &extensions, folder: Some(&folder), replicas: 1, work: &[], senders: &[] };
            let steps = planned(&[wanted], &Server { free: FREE, shares: BTreeMap::new() });
            steps.map_err(Failure::Every)?.into_iter().find_map(transacted).map(|(_, hash)| hash).ok_or(Failure::Unapplied)
        };
        let sql = files.iter().map(|(name, bytes)| (format!("{name}.sql"), bytes.clone())).collect::<BTreeMap<_, _>>();
        let first = hashed(&sql)?;
        prop_assert!(first.len() == 64 && first.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')), "64 lowercase hex digits: {}", first);
        let mut beside = sql.clone();
        beside.insert("README.md".to_owned(), other.clone());
        beside.insert("docs/notes.md".to_owned(), other);
        prop_assert_eq!(hashed(&beside)?, first.as_str(), "a file of another kind and a subfolder of none leave the hash");
        let (name, bytes) = sql.first_key_value().map(|(name, bytes)| (name.clone(), bytes.clone())).ok_or(Failure::Unfilled)?;
        let mut changed = sql.clone();
        changed.insert(name.clone(), bytes.iter().enumerate().map(|(at, byte)| if at == 0 { byte ^ flipped } else { *byte }).collect());
        prop_assert_ne!(hashed(&changed)?, first.as_str(), "one byte of `{}` changed", name);
        let mut renamed = sql.clone();
        renamed.remove(&name);
        renamed.insert(format!("-{name}"), bytes);
        prop_assert_ne!(hashed(&renamed)?, first.as_str(), "`{}` renamed", name);
        let mut moved = sql.clone();
        let mut order = sql.keys().cloned();
        let (one, two) = (order.next().ok_or(Failure::Unfilled)?, order.next().ok_or(Failure::Unfilled)?);
        if let Some(byte) = moved.get_mut(&one).and_then(Vec::pop) {
            moved.entry(two.clone()).or_default().insert(0, byte);
        }
        prop_assert_ne!(hashed(&moved)?, first, "a byte moved from `{}` to `{}`", one, two);
    }

    #[test]
    fn a_second_plan_over_what_the_first_left_takes_nothing(shares in {
        let logins = || option::of(prop_oneof![Just(Login::Passed), Just(Login::Refused), Just(Login::Retired)]);
        let named = || btree_set(select(vec!["hstore", "pg_trgm", "vector"]), 0..=3);
        let folders: Vec<&'static [(&'static str, &'static str)]> = vec![&SAMPLE, &[("001.sql", "create table item (id int);\n")], &[("README.md", "# none yet\n")]];
        let kept = (0..3_usize, any::<bool>(), named(), any::<bool>(), any::<bool>(), (any::<bool>(), any::<bool>()));
        let share = (any::<bool>(), option::of(select(folders)), named(), logins(), logins(), option::of(kept));
        let share = share.prop_map(|(asked, folder, extensions, runtime, migrator, database)| {
            let database = database.map(|(comment, related, held, owned, public, granted)| match (asked, folder) {
                (false, _) => (comment, related, held, owned, public, granted),
                (true, Some(_)) if comment == 1 => (1, related, held, owned, public, granted),
                (true, Some(_)) => (0, false, held, owned, public, granted),
                (true, None) => (0, related, held, owned, public, granted),
            });
            (asked, folder, extensions, [runtime, migrator], database)
        });
        btree_map("[a-z]{1,4}", share, 1..=4)
    }) {
        let both = |spelling: &str| [spelling.to_owned(), format!("{spelling}_owner")];
        let mut roles = BTreeMap::new();
        let mut databases = BTreeMap::new();
        for (app, (_, folder, _, logins, database)) in &shares {
            let spelling = format!("{app}_db");
            roles.extend(iter::zip(both(&spelling), *logins).filter_map(|(role, login)| Some((role, login?))));
            if let Some((comment, related, extensions, owned, public, (granted, bounded))) = database {
                let planned_fresh = folder.map(|files| plan_of(&[Ask { folder: Some(files), ..PORTFOLIO }], vec![])).transpose()?.transpose().map_err(Failure::Every)?;
                let hash = planned_fresh.map(|steps| steps.into_iter().find_map(transacted).map(|(_, written)| written).ok_or(Failure::Unapplied)).transpose()?;
                let comment = match (*comment, hash) {
                    (0, _) => None,
                    (1, Some(hash)) => Some(hash),
                    (_, _) => Some(OTHER.to_owned()),
                };
                let owner = if *owned { format!("{spelling}_owner") } else { spelling.clone() };
                let extensions = extensions.iter().map(|name| (*name).to_owned()).collect();
                let bound = bounded.then_some(Bound { connections: 1, temp: 1 });
                databases.insert(spelling, Database { owner, comment, related: *related, extensions, public: *public, granted: *granted, bound, work: None });
            }
        }
        let owners = shares.keys().map(|app| owner(app, "db")).collect::<Result<Vec<_>, Refusal>>()?;
        let asks = iter::zip(&shares, &owners).filter(|((_, (asked, ..)), _)| *asked).map(|((app, (_, folder, extensions, _, _)), owner)| {
            let extensions = extensions.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<_>>();
            (owner, format!("{app}_db"), extensions, folder.map(self::folder))
        }).collect::<Vec<_>>();
        let wanted = asks.iter().map(|(owner, spelling, extensions, files)| Wanted { owner, spelling, extensions, folder: files.as_ref(), replicas: 1, work: &[], senders: &[] }).collect::<Vec<_>>();
        let observe = |logins: &BTreeMap<String, Login>, made: &BTreeMap<String, Database>| -> Server {
            let shares = shares.keys().map(|app| {
                let spelling = format!("{app}_db");
                let held = both(&spelling).into_iter().filter_map(|role| logins.get(&role).copied().map(|login| (role, login))).collect();
                let database = made.get(&spelling).cloned();
                (spelling, Observed { roles: held, database })
            }).collect();
            Server { free: FREE, shares }
        };
        let first = planned(&wanted, &observe(&roles, &databases)).map_err(Failure::Every)?;
        for (app, (asked, folder, ..)) in &shares {
            let spelling = format!("{app}_db");
            let [runtime, migrator] = both(&spelling);
            let placed = |step: &Step| match step {
                Step::CreateRole { role } | Step::ResetPassword { role } | Step::EnableLogin { role } => (*role == runtime || *role == migrator, 0, None),
                Step::Retire { role } => (*role == runtime || *role == migrator, 0, Some(role.clone())),
                Step::CreateDatabase { name: database, owner: _ } | Step::Own { database, owner: _ } => (*database == spelling, 1, None),
                Step::Grant { database, owner: _ } => (*database == spelling, 2, None),
                Step::Bound { database, bound: _ } => (*database == spelling, 3, None),
                Step::CreateExtension { database, name: _ } => (*database == spelling, 4, None),
                Step::Install { database, mover: _ } | Step::Queue { database, row: _ } | Step::Use { database, role: _ } | Step::Send { database, role: _ } => (*database == spelling, 5, None),
                Step::Apply { database, files: _, hash: _ } => (*database == spelling, 6, None),
            };
            let mine = first.iter().map(placed).filter(|(touches, _, _)| *touches).collect::<Vec<_>>();
            prop_assert!(mine.is_sorted_by_key(|(_, rank, _)| *rank), "`{}` runs roles, database, grants, bounds, extensions, folder: {:?}", spelling, first);
            let retired = mine.iter().filter_map(|(_, _, retired)| retired.clone()).collect::<Vec<_>>();
            let allowed = match (asked, folder) {
                (true, Some(_)) => Vec::new(),
                (true, None) => vec![migrator.clone()],
                (false, _) => vec![runtime.clone(), migrator.clone()],
            };
            prop_assert!(retired.iter().all(|role| allowed.contains(role)), "`{}` asked {} retires {:?} alone: {:?}", spelling, asked, allowed, first);
            prop_assert!(*asked || retired.len() == mine.len(), "`{}` unasked takes `Retire` alone: {:?}", spelling, first);
        }
        for step in &first {
            match step {
                Step::CreateRole { role } | Step::ResetPassword { role } | Step::EnableLogin { role } => {
                    roles.insert(role.clone(), Login::Passed);
                }
                Step::Retire { role } => {
                    roles.insert(role.clone(), Login::Retired);
                }
                Step::CreateDatabase { name, owner } => {
                    databases.insert(name.clone(), Database { owner: owner.clone(), public: true, ..Database::default() });
                }
                Step::Own { database, owner } => {
                    databases.entry(database.clone()).or_default().owner.clone_from(owner);
                }
                Step::Grant { database, owner: _ } => {
                    let held = databases.entry(database.clone()).or_default();
                    (held.public, held.granted) = (false, true);
                }
                Step::Bound { database, bound } => {
                    databases.entry(database.clone()).or_default().bound = Some(*bound);
                }
                Step::CreateExtension { database, name } => {
                    databases.entry(database.clone()).or_default().extensions.insert(name.clone());
                }
                Step::Apply { database, files, hash } => {
                    let held = databases.entry(database.clone()).or_default();
                    held.comment = Some(hash.clone());
                    held.related |= !files.is_empty();
                }
                Step::Install { database: _, mover: _ } | Step::Queue { database: _, row: _ } | Step::Use { database: _, role: _ } | Step::Send { database: _, role: _ } => {}
            }
        }
        let second = planned(&wanted, &observe(&roles, &databases));
        prop_assert_eq!(second, Ok(Vec::new()), "after {:?}", first);
    }
}

// --- [STORE]

fn postgres() -> Result<Name, Refusal> { Name::try_new("postgres") }

fn share(roles: &[(&str, &str)]) -> Share { Share { secrets: roles.iter().map(|(role, text)| ((*role).to_owned(), (*text).into())).collect() } }

fn record(shares: Vec<(&str, Share)>) -> Result<Record, Refusal> {
    let held = Instance {
        secrets: BTreeMap::from([(Generated::Password, ONE.into())]),
        ports: BTreeMap::from([(5432, 49153), (6432, 49154)]),
        shares: shares.into_iter().map(|(spelling, share)| (spelling.to_owned(), share)).collect(),
    };
    let cache = Instance { secrets: BTreeMap::from([(Generated::Password, FIVE.into())]), ports: BTreeMap::from([(6379, 49155)]), shares: BTreeMap::new() };
    Ok(Record { instances: BTreeMap::from([(postgres()?, held), (Name::try_new("valkey-cache")?, cache)]) })
}

type Plain = BTreeMap<String, BTreeMap<String, String>>;

fn plain(instance: &Instance) -> Plain {
    instance.shares.iter().map(|(spelling, share)| (spelling.clone(), share.secrets.iter().map(|(role, text)| (role.clone(), text.expose_secret().to_owned())).collect())).collect()
}

fn found(record: &Record) -> Result<&Instance, Failure> { record.instances.get(&postgres()?).ok_or(Failure::Missing) }

fn drawn_form(text: &str) -> bool { text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_alphanumeric()) }

#[rstest]
#[case::fresh_share_stating_no_structure(vec![], &[Asked { spelling: "shop_db", holds: Holds::Login }], &[], &[("shop_db", "shop_db")])]
#[case::fresh_share_stating_structure(vec![], &[Asked { spelling: "portfolio_db", holds: Holds::Migrated }], &[], &[("portfolio_db", "portfolio_db"), ("portfolio_db", "portfolio_db_owner")])]
#[case::held_share_keeps_both(
    vec![("portfolio_db", share(&[("portfolio_db", TWO), ("portfolio_db_owner", THREE)]))],
    &[Asked { spelling: "portfolio_db", holds: Holds::Migrated }],
    &[("portfolio_db", "portfolio_db", TWO), ("portfolio_db", "portfolio_db_owner", THREE)],
    &[]
)]
#[case::structure_gained_draws_its_migrator(
    vec![("shop_db", share(&[("shop_db", TWO)]))],
    &[Asked { spelling: "shop_db", holds: Holds::Migrated }],
    &[("shop_db", "shop_db", TWO)],
    &[("shop_db", "shop_db_owner")]
)]
#[case::structure_dropped_keeps_its_migrator(
    vec![("portfolio_db", share(&[("portfolio_db", TWO), ("portfolio_db_owner", THREE)]))],
    &[Asked { spelling: "portfolio_db", holds: Holds::Login }],
    &[("portfolio_db", "portfolio_db", TWO), ("portfolio_db", "portfolio_db_owner", THREE)],
    &[]
)]
#[case::share_no_request_asks_stays(
    vec![("old_db", share(&[("old_db", THREE)]))],
    &[Asked { spelling: "shop_db", holds: Holds::Login }],
    &[("old_db", "old_db", THREE)],
    &[("shop_db", "shop_db")]
)]
#[case::nothing_asked(vec![("old_db", share(&[("old_db", THREE)]))], &[], &[("old_db", "old_db", THREE)], &[])]
fn a_share_keeps_each_held_password_and_draws_each_lacked(
    #[case] held: Vec<(&str, Share)>,
    #[case] asked: &[Asked<'_>],
    #[case] kept: &[(&str, &str, &str)],
    #[case] drawn: &[(&str, &str)],
) -> Result<(), Failure> {
    let after = shared(&record(held)?, &postgres()?, asked, StdRng::seed_from_u64(463));
    let shares = plain(found(&after)?);
    let want = kept.iter().map(|(spelling, role, _)| (*spelling, *role)).chain(drawn.iter().copied());
    let got = shares.iter().flat_map(|(spelling, roles)| roles.keys().map(move |role| (spelling.as_str(), role.as_str()))).collect::<BTreeSet<_>>();
    assert_eq!(got, want.collect::<BTreeSet<_>>(), "a password for each role of each share asked or held");
    let lost = kept.iter().filter(|(spelling, role, text)| shares.get(*spelling).and_then(|roles| roles.get(*role)).map(String::as_str) != Some(*text)).collect::<Vec<_>>();
    assert!(lost.is_empty(), "each held password kept: {lost:?}");
    let fresh = drawn.iter().map(|(spelling, role)| shares.get(*spelling).and_then(|roles| roles.get(*role))).collect::<Vec<_>>();
    assert!(fresh.iter().all(|text| text.is_some_and(|text| drawn_form(text))), "each lacked password drawn as 32 characters of digits and letters: {fresh:?}");
    let every = shares.values().flat_map(BTreeMap::values).cloned().chain([ONE, FIVE].map(str::to_owned)).collect::<BTreeSet<_>>();
    assert_eq!(every.len(), shares.values().map(BTreeMap::len).sum::<usize>() + 2, "each password its own: {shares:?}");
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn every_share_keeps_what_is_held_and_draws_what_is_lacked(
        wants in btree_map("[a-z][a-z0-9-]{0,5}_[a-z][a-z0-9]{0,5}", (any::<bool>(), option::of(("[A-Za-z0-9]{32}", "[A-Za-z0-9]{32}"))), 1..=4),
        seed in any::<u64>(),
    ) {
        let held = wants.iter().filter_map(|(spelling, (structured, held))| {
            held.as_ref().map(|(runtime, migrator)| {
                let passwords = [Some((spelling.clone(), runtime.as_str())), structured.then(|| (format!("{spelling}_owner"), migrator.as_str()))].into_iter().flatten();
                (spelling.as_str(), Share { secrets: passwords.map(|(role, text)| (role, text.into())).collect() })
            })
        });
        let before = record(held.collect())?;
        let asked = wants.iter().map(|(spelling, (structured, _))| Asked { spelling, holds: if *structured { Holds::Migrated } else { Holds::Login } }).collect::<Vec<_>>();
        let after = shared(&before, &postgres()?, &asked, StdRng::seed_from_u64(seed));
        let (one, other) = (found(&after)?, found(&before)?);
        prop_assert_eq!(plain(one).keys().cloned().collect::<BTreeSet<_>>(), wants.keys().cloned().collect::<BTreeSet<_>>(), "a share of each asked spelling");
        let mut every = BTreeSet::from([ONE.to_owned(), FIVE.to_owned()]);
        for (spelling, (structured, stated)) in &wants {
            let texts = plain(one).get(spelling).cloned().unwrap_or_default();
            let roles = [Some(spelling.clone()), structured.then(|| format!("{spelling}_owner"))].into_iter().flatten().collect::<BTreeSet<_>>();
            prop_assert_eq!(texts.keys().cloned().collect::<BTreeSet<_>>(), roles, "the roles of `{}`", spelling);
            let kept = stated.iter().flat_map(|(runtime, migrator)| [(spelling.clone(), runtime.clone()), (format!("{spelling}_owner"), migrator.clone())]);
            let kept = kept.filter(|(role, _)| texts.contains_key(role)).collect::<BTreeMap<_, _>>();
            prop_assert!(kept.iter().all(|(role, text)| texts.get(role) == Some(text)), "`{}` keeps each held password: {:?}", spelling, texts);
            prop_assert!(texts.iter().all(|(role, text)| kept.contains_key(role) || drawn_form(text)), "`{}` draws each lacked one as 32 characters of digits and letters: {:?}", spelling, texts);
            every.extend(texts.into_values());
        }
        prop_assert_eq!(every.len(), 2 + wants.values().map(|(structured, _)| if *structured { 2 } else { 1 }).sum::<usize>(), "no two passwords alike");
        let own = |instance: &Instance| (instance.ports.clone(), instance.secrets.iter().map(|(secret, text)| (*secret, text.expose_secret().to_owned())).collect::<BTreeMap<_, _>>());
        prop_assert_eq!(own(one), own(other), "the instance's own ports and password");
        let cache = Name::try_new("valkey-cache")?;
        let others = |record: &Record| record.instances.get(&cache).map(|instance| (own(instance), plain(instance)));
        prop_assert_eq!(others(&after), others(&before), "every other instance");
    }
}
