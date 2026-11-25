//! Database shares (slice S7 of `docs/research/phase-06-plan.md`): a request's structure folder resolved against its app's folder, the steps a
//! plan takes for each database share over what a driver observed of its roles and its database, the folder those steps apply and the hash its
//! database's comment holds, and the password each role keeps in the store's record, written before the slice's code from decisions 277, 278,
//! 286, 328 to 330, 337, 461 to 463, and 546 of `DESIGN.md` section 16 as amended on 2026-11-25.
//!
//! Interface these tests are written against:
//! - `zirbana_resolver::ShareKind::Database { extensions: BTreeSet<String>, structure: Option<zirbana_catalog::Structure> }`, its `folder` the
//!   request's folder joined to its app's source folder, read here by its components with each `.` dropped, and its `allow` as stated
//! - `zirbana_planner::share::Wanted<'wanted> { owner: &'wanted Owner, spelling: &'wanted str, extensions: &'wanted BTreeSet<String>, folder:
//!   Option<&'wanted BTreeMap<PathBuf, Vec<u8>>> }`: a database share a request wants, by its spelling inside PostgreSQL (decision 271), and
//!   where the request states `structure` every file under its folder by its path relative to the folder, as the binary read it
//! - `zirbana_planner::share::Observed { roles: BTreeMap<String, Login>, database: Option<Database> }`, deriving `Debug`, `Clone`, and
//!   `Default`: each role of a share `pg_roles` holds by its name, and its database where `pg_database` holds one (decision 277)
//! - `zirbana_planner::share::Login::{Passed, Refused, Retired}`, deriving `Debug`, `Clone`, `PartialEq`, and `Eq`: a role that logs in with its
//!   record's password, one refused on its password, and one `pg_roles` holds with no `rolcanlogin` (decision 461)
//! - `zirbana_planner::share::Database { comment: Option<String>, related: bool, extensions: BTreeSet<String> }`, deriving `Debug`, `Clone`,
//!   and `Default`: the comment `shobj_description` reads, whether any relation sits in its schemas, and `pg_extension` of it (decision 462)
//! - `zirbana_planner::share::Step`, deriving `Debug`, `Clone`, `PartialEq`, and `Eq`, with `CreateRole { role }`, `ResetPassword { role }`,
//!   `EnableLogin { role }`, `Retire { role }`, `CreateDatabase { name, owner }`, `CreateExtension { database, name }`, each field a `String`,
//!   and `Apply { database: String, files: Vec<(PathBuf, Vec<u8>)>, hash: String }`, the folder's transaction ending with its comment
//! - `zirbana_planner::share::planned(wanted: &[Wanted<'_>], observed: &BTreeMap<String, Observed>) -> Result<Vec<Step>, NEVec<Refusal>>`: the
//!   steps of one instance's database shares, `observed` holding each share its record holds or a request wants by spelling, a spelling it
//!   lacks read as nothing observed, every refusal reported together
//! - `zirbana_store::Asked<'asked> { spelling: &'asked str, structured: bool }`, `zirbana_store::Share { secrets: BTreeMap<String,
//!   SecretString> }`, which holds no hash (decision 462), and `zirbana_store::shared<R: CryptoRng>(record: &Record, instance: &Name, asked:
//!   &[Asked<'_>], random: R) -> Record`
//!
//! A share's roles are `<spelling>` and, where its request states `structure`, its migrator `<spelling>_owner` (decisions 328 and 329). Steps of
//! one share run in the order of what each needs: its roles, its database, its extensions, its folder, each kind in byte order of its names
//! (rule 11 of `STANDARD.md` section 02). Constants left to the code: `STRUCTURE`, `CHANGED`, and `NESTED`, the words of a refused folder, and
//! `FRAMED`, the hash under one framing of decision 462's "by name and bytes". Tested live in
//! `live-tests/tests/database_share_holds_its_grants.rs`, described in this suite's report: each statement of decisions 277, 329, and 330 read
//! back, each login outcome through `PgBouncer`, a retired role refused, and the connection of decision 546 under each `PG*` variable. This
//! file reads as it does once it sits at `tests/src/shares.rs` with `mod shares;` in `tests/src/lib.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use nonempty_collections::NEVec;
use proptest::collection::{btree_map, btree_set, vec};
use proptest::option;
use proptest::prelude::{Just, ProptestConfig, Strategy, TestCaseError, any, prop_assert, prop_assert_eq, prop_assert_ne, prop_oneof, proptest};
use proptest::sample::select;
use rand::SeedableRng as _;
use rand::rngs::StdRng;
use rstest::rstest;
use secrecy::ExposeSecret as _;
use zirbana_catalog::Structure;
use zirbana_planner::share::{Database, Login, Observed, Step, Wanted, planned};
use zirbana_resolver::{ShareKind, resolved};
use zirbana_store::{Asked, Instance, Record, Share, shared};
use zirbana_types::{By, Field, Generated, Id, Key, Name, Os, Owner, Refusal, Subject};

use crate::document::checked;

/// Field a refused folder names: the request's `structure`; no decision spells it.
const STRUCTURE: Field = Field::Structure;

/// Word of a folder whose hash differs from the one its database's comment holds, or a database holding a relation and no comment, refused
/// until step 04 builds the diff tool (decisions 337 and 462); no decision spells it.
const CHANGED: By = By::Changed;

/// Word of a folder holding a subfolder that holds a `.sql` file, refused at planning (decision 337); no decision spells it.
const NESTED: By = By::Nested;

/// The SHA-256 of no bytes, the FIPS 180-2 vector `printf '' | shasum -a 256` prints: the hash of a folder holding no `.sql` file under any
/// framing that writes each file's pieces and nothing else.
const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// A folder of two `.sql` files, the second reading the first's table.
const SAMPLE: [(&str, &str); 2] = [("001_init.sql", "create table note (body text);\n"), ("002_index.sql", "create index on note (body);\n")];

/// The hash of `SAMPLE` with each name and each file's bytes behind its length as eight big-endian bytes, in byte order of names, as decision
/// 363's hash frames its pieces with the request's form left out, computed by Python's `hashlib` once; decision 462 states no framing.
const FRAMED: &str = "cf6771188c22859103b6aef437396cb729549646533a9bb0e2e5df1efa1ddc29";

/// A comment no folder's hash gives.
const OTHER: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

/// PostgreSQL's own password in every record, 32 letters and digits written by hand as decision 286 draws it.
const ONE: &str = "q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP";

/// A share's runtime role's password, written by hand.
const TWO: &str = "Wn4Bt7Qe2RaK9vXc0LsM6hDy3JpZ8uGf";

/// A share's migrator's password, written by hand.
const THREE: &str = "e5Tg1NkV8wHq4YbC7zRm0XdL2fAs9PjU";

/// Valkey's default user's password, written by hand.
const FIVE: &str = "m2Xp8Gd5Sj1Wq7Fb4Ln0Vz6Hk3Tr9YcA";

/// What fails a case before its assertions run.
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
}

/// One request's database share as a row states it: its owner's app and key, its spelling, its extensions, and the files of its folder where
/// it states `structure`.
#[derive(Debug, Clone, Copy)]
struct Ask {
    app: &'static str,
    key: &'static str,
    spelling: &'static str,
    extensions: &'static [&'static str],
    folder: Option<&'static [(&'static str, &'static str)]>,
}

/// `shop.db`, a request stating no `structure`.
const SHOP: Ask = Ask { app: "shop", key: "db", spelling: "shop_db", extensions: &[], folder: None };

/// `portfolio.db`, a request stating `vector` and the folder `SAMPLE`.
const PORTFOLIO: Ask = Ask { app: "portfolio", key: "db", spelling: "portfolio_db", extensions: &["vector"], folder: Some(&SAMPLE) };

/// A request's owner by its app and key.
fn owner(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? }) }

/// A folder's files by their paths relative to it.
fn folder(files: &[(&str, &str)]) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect() }

/// A set of names.
fn names(of: &[&str]) -> BTreeSet<String> { of.iter().map(|name| (*name).to_owned()).collect() }

/// What a driver observed of one share: these roles and this database.
fn seen(roles: Vec<(&str, Login)>, database: Option<Database>) -> Observed { Observed { roles: roles.into_iter().map(|(role, login)| (role.to_owned(), login)).collect(), database } }

/// A database `pg_database` holds, with this comment, a relation or none, and these extensions.
fn held(comment: Option<&str>, related: bool, extensions: &[&str]) -> Option<Database> { Some(Database { comment: comment.map(str::to_owned), related, extensions: names(extensions) }) }

/// What a driver observed of a share whose every role logs in, over this database.
fn passed(ask: Ask, database: Option<Database>) -> Observed {
    let roles = [Some(ask.spelling.to_owned()), ask.folder.map(|_| format!("{}_owner", ask.spelling))];
    Observed { roles: roles.into_iter().flatten().map(|role| (role, Login::Passed)).collect(), database }
}

/// The steps of these requests over what was observed of each spelling.
fn plan_of(asks: &[Ask], observed: Vec<(&str, Observed)>) -> Result<Result<Vec<Step>, NEVec<Refusal>>, Refusal> {
    let owned = asks.iter().map(|ask| Ok((owner(ask.app, ask.key)?, names(ask.extensions), ask.folder.map(folder)))).collect::<Result<Vec<_>, Refusal>>()?;
    let wanted = asks.iter().zip(&owned).map(|(ask, (owner, extensions, files))| Wanted { owner, spelling: ask.spelling, extensions, folder: files.as_ref() }).collect::<Vec<_>>();
    Ok(planned(&wanted, &observed.into_iter().map(|(spelling, seen)| (spelling.to_owned(), seen)).collect()))
}

/// A folder's field of this request refused by this word.
fn refused(ask: Ask, by: By) -> Result<Refusal, Refusal> { Ok(Refusal::Unhonored { subject: Subject::Owner(owner(ask.app, ask.key)?), field: STRUCTURE, by }) }

/// `CREATE ROLE "<role>" LOGIN PASSWORD`.
fn create_role(role: &str) -> Step { Step::CreateRole { role: role.to_owned() } }

/// `ALTER ROLE "<role>" PASSWORD`, which the plan reports.
fn reset_password(role: &str) -> Step { Step::ResetPassword { role: role.to_owned() } }

/// `ALTER ROLE "<role>" LOGIN`.
fn enable_login(role: &str) -> Step { Step::EnableLogin { role: role.to_owned() } }

/// `ALTER ROLE "<role>" NOLOGIN`.
fn retire(role: &str) -> Step { Step::Retire { role: role.to_owned() } }

/// `CREATE DATABASE "<name>" OWNER "<owner>"` with the grants and default privileges decisions 277, 329, and 330 state.
fn create_database(name: &str, owner: &str) -> Step { Step::CreateDatabase { name: name.to_owned(), owner: owner.to_owned() } }

/// `CREATE EXTENSION IF NOT EXISTS` of this name, connected to this database.
fn create_extension(database: &str, name: &str) -> Step { Step::CreateExtension { database: database.to_owned(), name: name.to_owned() } }

/// The folder's transaction over these files in this order, as its migrator, ending with `COMMENT ON DATABASE` of this hash.
fn apply(database: &str, files: &[(&str, &str)], hash: &str) -> Step {
    Step::Apply { database: database.to_owned(), files: files.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect(), hash: hash.to_owned() }
}

/// Asserts that a plan holds each step of `want` and no other, in any order, `want` holding no step twice.
#[track_caller]
fn assert_steps(got: &Result<Vec<Step>, NEVec<Refusal>>, want: &[Step], context: &str) {
    let same = matches!(got, Ok(steps) if steps.len() == want.len() && want.iter().all(|step| steps.contains(step)));
    assert!(same, "{context}\n  got:  {got:?}\n  want: {want:?}");
}

/// Asserts that a plan is refused for each of `want` and nothing else, in any order.
#[track_caller]
fn assert_refused(got: &Result<Vec<Step>, NEVec<Refusal>>, want: &[Refusal], context: &str) {
    let same = matches!(got, Err(refusals) if refusals.len().get() == want.len() && want.iter().all(|refusal| refusals.contains(refusal)));
    assert!(same, "{context}\n  got:  {got:?}\n  want: {want:?}");
}

// --- [RESOLVED]

/// A document of backend `studio` holding one app on this source whose request `db` states these fields of `postgres`.
fn document(source: &str, postgres: &str) -> String {
    format!(r#"{{"schema":"<version>","backend":"studio","apps":[{{"id":"app:portfolio","source":{source},"needs":{{"db":{{"postgres":{postgres}}}}}}}]}}"#)
}

/// Each database share `local` resolves from a document's text: its extensions and its structure.
fn databases(text: &str) -> Result<Vec<(BTreeSet<String>, Option<Structure>)>, Failure> {
    let resources = resolved(&checked(text)?.map_err(Failure::Every)?, Os::Linux).map_err(Failure::Every)?;
    Ok(resources
        .instances
        .into_iter()
        .flat_map(|instance| instance.shares)
        .filter_map(|share| match share.kind {
            ShareKind::Database { extensions, structure } => Some((extensions, structure)),
            ShareKind::Bucket | ShareKind::Prefix | ShareKind::Queue | ShareKind::Stream => None,
        })
        .collect())
}

/// A path by its components with each `.` dropped, so `./a/./b` and `a/b` read alike and `a/../b` does not.
fn components(path: &Path) -> Vec<String> { path.components().filter(|part| *part != Component::CurDir).map(|part| part.as_os_str().to_string_lossy().into_owned()).collect() }

/// Decisions 337 and 461 with the plan's S7 row: a request's `structure` reaches its resolved share, where `crates/resolver/src/parts.rs:210`
/// drops it, its folder joined to the folder of its app's source and its hazards as stated, in its word form and its fields form, on each base
/// whose source names a folder.
#[rstest]
#[case::node_package_under_the_word_form(r#"{"node":{"folder":"./apps/portfolio"}}"#, r#"{"structure":"./sql"}"#, &["apps", "portfolio", "sql"], &[])]
#[case::python_project_under_the_fields_form(
    r#"{"python":{"folder":"./services/billing"}}"#,
    r#"{"structure":{"folder":"./db/schema","allow":["<hazard>"]}}"#,
    &["services", "billing", "db", "schema"],
    &["<hazard>"]
)]
#[case::rust_crate_beside_its_extensions(r#"{"rust":{"folder":"./crates/api"}}"#, r#"{"extensions":["vector"],"structure":"./migrations"}"#, &["crates", "api", "migrations"], &[])]
fn a_structure_folder_resolves_against_its_apps_folder(#[case] source: &str, #[case] postgres: &str, #[case] folder: &[&str], #[case] allow: &[&str]) -> Result<(), Failure> {
    let text = document(source, postgres);
    let got = databases(&text)?.into_iter().map(|(_, structure)| structure.map(|structure| (components(Path::new(&structure.folder)), structure.allow))).collect::<Vec<_>>();
    let want = vec![Some((folder.iter().map(|part| (*part).to_owned()).collect::<Vec<_>>(), allow.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>()))];
    assert_eq!(got, want, "{text}");
    Ok(())
}

/// Decisions 277 and 328: a request stating no `structure` resolves to a share holding none, beside the extensions it states.
#[test]
fn a_request_stating_no_structure_resolves_to_none_beside_its_extensions() -> Result<(), Failure> {
    let text = document(r#"{"node":{"folder":"./apps/portfolio"}}"#, r#"{"extensions":["vector","pg_trgm"]}"#);
    let got = databases(&text)?.into_iter().map(|(extensions, structure)| (extensions, structure.is_none())).collect::<Vec<_>>();
    assert_eq!(got, vec![(names(&["pg_trgm", "vector"]), true)], "{text}");
    Ok(())
}

// --- [FOLDER]

/// Decision 337: a folder applies the `.sql` files directly inside it, in byte order of their names, each as the bytes read, and nothing else:
/// no file of another extension, no subfolder holding none, and no name that holds `.sql` without ending it.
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
    let got = plan_of(&[ask], vec![(ask.spelling, passed(ask, held(None, false, &["vector"])))])?;
    let got = got.map(|steps| steps.into_iter().filter_map(|step| if let Step::Apply { files, .. } = step { Some(files) } else { None }).collect::<Vec<_>>());
    let want = applied.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect::<Vec<_>>();
    assert_eq!(got, Ok(vec![want]), "one transaction over {files:?}");
    Ok(())
}

/// Decision 462: the comment a folder writes is the SHA-256 of its `.sql` files by name and bytes, `EMPTY` for a folder of none and `FRAMED`
/// for `SAMPLE`, whatever other file sits beside them.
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
    let got = got.map(|steps| steps.into_iter().filter_map(|step| if let Step::Apply { hash, .. } = step { Some(hash) } else { None }).collect::<Vec<_>>());
    assert_eq!(got, Ok(vec![hash.to_owned()]), "the comment over {files:?}");
    Ok(())
}

/// Decision 462's "by name and bytes": a file holding the next file's name in its bytes hashes apart from the two files it reads as when names
/// and bytes are joined with nothing between them.
#[test]
fn a_file_holding_the_next_files_name_hashes_apart_from_the_two_files() -> Result<(), Refusal> {
    let hash = |files: &'static [(&'static str, &'static str)]| -> Result<Vec<String>, Refusal> {
        let ask = Ask { folder: Some(files), ..PORTFOLIO };
        let steps = plan_of(&[ask], vec![])?.unwrap_or_default();
        Ok(steps.into_iter().filter_map(|step| if let Step::Apply { hash, .. } = step { Some(hash) } else { None }).collect())
    };
    let (one, two) = (hash(&[("a.sql", "select 1;b.sqlselect 2;")])?, hash(&[("a.sql", "select 1;"), ("b.sql", "select 2;")])?);
    assert!(one.len() == 1 && two.len() == 1 && one != two, "one hash each, apart: {one:?} and {two:?}");
    Ok(())
}

/// Decision 337: a folder holding a subfolder that holds a `.sql` file is refused at planning, at any depth, over a fresh database and over one
/// its comment matches alike, since such a file would be skipped in silence.
#[rstest]
#[case::one_deep_over_a_fresh_database(&[("001_init.sql", "select 1;\n"), ("old/000_seed.sql", "select 0;\n")], None)]
#[case::two_deep_over_a_fresh_database(&[("001_init.sql", "select 1;\n"), ("archive/2026/000_seed.sql", "select 0;\n")], None)]
#[case::one_deep_beside_no_other_file_over_a_matching_database(&[("old/000_seed.sql", "select 0;\n")], Some(EMPTY))]
fn a_folder_holding_a_subfolder_of_sql_is_refused_at_planning(#[case] files: &'static [(&'static str, &'static str)], #[case] comment: Option<&str>) -> Result<(), Refusal> {
    let ask = Ask { folder: Some(files), ..PORTFOLIO };
    let got = plan_of(&[ask], vec![(ask.spelling, seen(vec![], comment.and_then(|comment| held(Some(comment), true, &["vector"]))))])?;
    assert_refused(&got, &[refused(ask, NESTED)?], &format!("{files:?}"));
    Ok(())
}

// --- [DATABASE]

/// Decisions 277, 328 to 330, and 462: a share whose roles log in takes, over its observed database, what its database lacks: a database
/// missing is made under its owner, the migrator where the request states `structure`, an extension `pg_extension` lacks is created and none
/// dropped, and a folder applies to a database made fresh or to one holding no comment and no relation, a failed folder's; a database whose
/// comment matches takes nothing, holding a relation or none.
#[rstest]
#[case::structured_database_missing(
    PORTFOLIO,
    None,
    vec![create_database("portfolio_db", "portfolio_db_owner"), create_extension("portfolio_db", "vector"), apply("portfolio_db", &SAMPLE, FRAMED)]
)]
#[case::empty_database_with_no_comment_and_no_relation(PORTFOLIO, held(None, false, &[]), vec![create_extension("portfolio_db", "vector"), apply("portfolio_db", &SAMPLE, FRAMED)])]
#[case::empty_database_holding_its_extension(PORTFOLIO, held(None, false, &["vector"]), vec![apply("portfolio_db", &SAMPLE, FRAMED)])]
#[case::matching_comment_over_relations(PORTFOLIO, held(Some(FRAMED), true, &["vector"]), vec![])]
#[case::matching_comment_over_no_relation(PORTFOLIO, held(Some(FRAMED), false, &["vector"]), vec![])]
#[case::matching_comment_lacking_an_extension_asked_since(PORTFOLIO, held(Some(FRAMED), true, &[]), vec![create_extension("portfolio_db", "vector")])]
#[case::matching_comment_holding_an_extension_no_longer_asked(PORTFOLIO, held(Some(FRAMED), true, &["vector", "pg_trgm"]), vec![])]
#[case::unstructured_database_missing(SHOP, None, vec![create_database("shop_db", "shop_db")])]
#[case::unstructured_database_holding_relations(SHOP, held(None, true, &[]), vec![])]
#[case::unstructured_database_holding_none(SHOP, held(None, false, &[]), vec![])]
#[case::extensions_in_byte_order(
    Ask { extensions: &["vector", "hstore", "pg_trgm"], ..SHOP },
    None,
    vec![create_database("shop_db", "shop_db"), create_extension("shop_db", "hstore"), create_extension("shop_db", "pg_trgm"), create_extension("shop_db", "vector")]
)]
fn a_share_takes_what_its_database_lacks(#[case] ask: Ask, #[case] database: Option<Database>, #[case] want: Vec<Step>) -> Result<(), Refusal> {
    let context = format!("`{}` over {database:?}", ask.spelling);
    let got = plan_of(&[ask], vec![(ask.spelling, passed(ask, database))])?;
    assert_eq!(got, Ok(want), "{context}");
    Ok(())
}

/// Decisions 337 and 462, each half of "no comment and no relation" deciding alone: a database whose comment differs from its folder's hash,
/// one holding a relation and no comment, and one whose request dropped `structure` while its comment stays, are refused by the request's
/// owner, and none takes a step.
#[rstest]
#[case::other_comment_over_no_relation(PORTFOLIO, held(Some(OTHER), false, &["vector"]))]
#[case::other_comment_over_relations(PORTFOLIO, held(Some(OTHER), true, &["vector"]))]
#[case::no_comment_over_relations(PORTFOLIO, held(None, true, &["vector"]))]
#[case::structure_dropped_while_its_comment_stays(Ask { app: "portfolio", key: "db", spelling: "portfolio_db", ..SHOP }, held(Some(FRAMED), true, &[]))]
fn a_folder_changed_over_its_database_is_refused_by_its_owner(#[case] ask: Ask, #[case] database: Option<Database>) -> Result<(), Refusal> {
    let context = format!("`{}` over {database:?}", ask.spelling);
    let got = plan_of(&[ask], vec![(ask.spelling, passed(ask, database))])?;
    assert_refused(&got, &[refused(ask, CHANGED)?], &context);
    Ok(())
}

// --- [ROLES]

/// Decisions 328, 329, 461, and 463: each role of a share takes what its login lacks, made where `pg_roles` lacks it, its password reset where
/// its login is refused, its login enabled where it is retired and its share asked again, and nothing where it logs in.
#[rstest]
#[case::role_missing(SHOP, vec![], vec![create_role("shop_db")])]
#[case::role_logging_in(SHOP, vec![("shop_db", Login::Passed)], vec![])]
#[case::password_refused(SHOP, vec![("shop_db", Login::Refused)], vec![reset_password("shop_db")])]
#[case::retired_and_asked_again(SHOP, vec![("shop_db", Login::Retired)], vec![enable_login("shop_db")])]
#[case::migrator_refused_beside_a_runtime_role_logging_in(PORTFOLIO, vec![("portfolio_db", Login::Passed), ("portfolio_db_owner", Login::Refused)], vec![reset_password("portfolio_db_owner")])]
#[case::runtime_role_retired_and_migrator_missing(PORTFOLIO, vec![("portfolio_db", Login::Retired)], vec![enable_login("portfolio_db"), create_role("portfolio_db_owner")])]
fn a_role_takes_what_its_login_lacks(#[case] ask: Ask, #[case] roles: Vec<(&str, Login)>, #[case] want: Vec<Step>) -> Result<(), Refusal> {
    let database = if ask.folder.is_some() { held(Some(FRAMED), true, &["vector"]) } else { held(None, true, &[]) };
    let context = format!("`{}` holding {roles:?}", ask.spelling);
    let got = plan_of(&[ask], vec![(ask.spelling, seen(roles, database))])?;
    assert_eq!(got, Ok(want), "{context}");
    Ok(())
}

/// Decisions 328, 329, 337, and 461: a share of which nothing is observed takes each of its roles, then its database under its owner, then its
/// extensions, then its folder, the same whether `observed` lacks its spelling or holds it with nothing.
#[rstest]
#[case::spelling_absent(vec![])]
#[case::spelling_holding_nothing(vec![("portfolio_db", Observed::default())])]
fn a_share_of_which_nothing_is_observed_takes_every_step_in_order(#[case] observed: Vec<(&str, Observed)>) -> Result<(), Refusal> {
    let got = plan_of(&[PORTFOLIO], observed)?;
    let want = vec![
        create_role("portfolio_db"),
        create_role("portfolio_db_owner"),
        create_database("portfolio_db", "portfolio_db_owner"),
        create_extension("portfolio_db", "vector"),
        apply("portfolio_db", &SAMPLE, FRAMED),
    ];
    assert_eq!(got, Ok(want), "a fresh structured share");
    Ok(())
}

// --- [RETIRED]

/// Decisions 278 and 463: a share the record holds and no request asks sets each role that still logs in, or is refused on its password, to
/// `NOLOGIN`, and takes nothing for a role already retired or missing and nothing of its database, which keeps its data.
#[rstest]
#[case::logging_in(vec![("old_db", Login::Passed)], &[retire("old_db")])]
#[case::refused_on_its_password(vec![("old_db", Login::Refused)], &[retire("old_db")])]
#[case::already_retired(vec![("old_db", Login::Retired)], &[])]
#[case::missing(vec![], &[])]
#[case::structured_with_its_migrator_retired(vec![("old_db", Login::Passed), ("old_db_owner", Login::Retired)], &[retire("old_db")])]
#[case::structured_with_both_logging_in(vec![("old_db", Login::Passed), ("old_db_owner", Login::Passed)], &[retire("old_db"), retire("old_db_owner")])]
fn a_share_no_request_asks_is_retired_and_keeps_its_database(#[case] roles: Vec<(&str, Login)>, #[case] want: &[Step]) -> Result<(), Refusal> {
    let context = format!("`old_db` holding {roles:?}");
    let got = plan_of(&[], vec![("old_db", seen(roles, held(Some(FRAMED), true, &["vector"])))])?;
    assert_steps(&got, want, &context);
    Ok(())
}

/// Decisions 337, 461, 462, and 463, every share of one instance in one plan: a share asked keeps beside one retired, and a share asked again
/// beside a fresh one, each taking its own steps alone.
#[test]
fn shares_asked_and_retired_plan_together() -> Result<(), Refusal> {
    let fresh = Ask { app: "blog", key: "db", spelling: "blog_db", ..SHOP };
    let got = plan_of(
        &[SHOP, PORTFOLIO, fresh],
        vec![
            ("shop_db", seen(vec![("shop_db", Login::Retired)], held(None, true, &[]))),
            ("portfolio_db", seen(vec![("portfolio_db", Login::Passed), ("portfolio_db_owner", Login::Passed)], held(Some(FRAMED), true, &["vector"]))),
            ("old_db", seen(vec![("old_db", Login::Passed)], held(None, true, &[]))),
        ],
    )?;
    assert_steps(&got, &[enable_login("shop_db"), retire("old_db"), create_role("blog_db"), create_database("blog_db", "blog_db")], "four shares of one instance");
    Ok(())
}

// --- [REFUSED]

/// Decisions 337 and 462: every refused folder of one instance is reported together, each by its request's owner, beside a share that plans.
#[test]
fn every_refused_folder_of_an_instance_is_reported_together() -> Result<(), Refusal> {
    let (changed, related, nested) = (
        Ask { app: "a", key: "db", spelling: "a_db", ..PORTFOLIO },
        Ask { app: "b", key: "db", spelling: "b_db", ..PORTFOLIO },
        Ask { app: "c", key: "db", spelling: "c_db", folder: Some(&[("old/001.sql", "select 1;\n")]), ..PORTFOLIO },
    );
    let got = plan_of(
        &[changed, SHOP, related, nested],
        vec![("a_db", passed(changed, held(Some(OTHER), true, &["vector"]))), ("b_db", passed(related, held(None, true, &["vector"]))), ("c_db", passed(nested, None))],
    )?;
    assert_refused(&got, &[refused(changed, CHANGED)?, refused(related, CHANGED)?, refused(nested, NESTED)?], "three refused folders beside `shop_db`");
    Ok(())
}

// --- [PROPERTIES]

/// Folders a generated share states: `SAMPLE`, one file making a table, and one holding no `.sql` file.
const FOLDERS: [&[(&str, &str)]; 3] = [&SAMPLE, &[("001.sql", "create table item (id int);\n")], &[("README.md", "# none yet\n")]];

/// Extensions a generated share asks or a generated database holds.
const EXTENSIONS: [&str; 3] = ["hstore", "pg_trgm", "vector"];

/// What a generated share's database holds: which comment, `None`, its folder's hash, or `OTHER`, whether a relation sits in it, and its
/// extensions.
type Kept = (usize, bool, BTreeSet<&'static str>);

/// One generated share: whether a request asks it, which of `FOLDERS` it states where it states one, its extensions, the logins of its runtime
/// role and of its migrator, and its database.
#[derive(Debug, Clone)]
struct Seeded {
    asked: bool,
    folder: Option<usize>,
    extensions: BTreeSet<&'static str>,
    runtime: Option<Login>,
    migrator: Option<Login>,
    database: Option<Kept>,
}

/// A role's login, or `None` where `pg_roles` lacks it.
fn logins() -> impl Strategy<Value = Option<Login>> { option::of(prop_oneof![Just(Login::Passed), Just(Login::Refused), Just(Login::Retired)]) }

/// Shares of one instance by app name, each spelled `<app>_db`, one to four, the state of an asked share's database one a plan accepts: none, or
/// for a folder no comment over no relation or its folder's hash over either, and for no folder no comment over either.
fn instance_shares() -> impl Strategy<Value = BTreeMap<String, Seeded>> {
    let extensions = || btree_set(select(EXTENSIONS.to_vec()), 0..=3);
    let share = (any::<bool>(), option::of(0..FOLDERS.len()), extensions(), logins(), logins(), option::of((0..3_usize, any::<bool>(), extensions())));
    let share = share.prop_map(|(asked, folder, extensions, runtime, migrator, database)| {
        let database = database.map(|(comment, related, held)| match (asked, folder) {
            (false, _) => (comment, related, held),
            (true, Some(_)) if comment == 1 => (1, related, held),
            (true, Some(_)) => (0, false, held),
            (true, None) => (0, related, held),
        });
        Seeded { asked, folder, extensions, runtime, migrator, database }
    });
    btree_map("[a-z]{1,4}", share, 1..=4)
}

/// The hash a fresh plan of a share stating this folder writes as its database's comment.
fn hash_of(files: &'static [(&'static str, &'static str)]) -> Result<String, TestCaseError> {
    let steps = plan_of(&[Ask { folder: Some(files), ..PORTFOLIO }], vec![])?.map_err(|refused| TestCaseError::fail(format!("{refused:?}")))?;
    steps.into_iter().find_map(|step| if let Step::Apply { hash, .. } = step { Some(hash) } else { None }).ok_or_else(|| TestCaseError::fail("no folder applied"))
}

/// What a server holds once a plan's steps ran, by role and by database, each role a step touched logging in with its record's password and
/// each retired one refused at login, each folder leaving its hash and a relation where it applied a file.
fn ran(mut roles: BTreeMap<String, Login>, mut databases: BTreeMap<String, Database>, steps: &[Step]) -> (BTreeMap<String, Login>, BTreeMap<String, Database>) {
    for step in steps {
        match step {
            Step::CreateRole { role } | Step::ResetPassword { role } | Step::EnableLogin { role } => {
                roles.insert(role.clone(), Login::Passed);
            }
            Step::Retire { role } => {
                roles.insert(role.clone(), Login::Retired);
            }
            Step::CreateDatabase { name, owner: _ } => {
                databases.insert(name.clone(), Database::default());
            }
            Step::CreateExtension { database, name } => {
                databases.entry(database.clone()).or_default().extensions.insert(name.clone());
            }
            Step::Apply { database, files, hash } => {
                let held = databases.entry(database.clone()).or_default();
                held.comment = Some(hash.clone());
                held.related |= !files.is_empty();
            }
        }
    }
    (roles, databases)
}

/// Each role of a share a plan reads: an asked share's own, and both an unasked share may hold.
fn roles_of(spelling: &str, share: &Seeded) -> Vec<String> {
    let migrator = !share.asked || share.folder.is_some();
    [Some(spelling.to_owned()), migrator.then(|| format!("{spelling}_owner"))].into_iter().flatten().collect()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Decision 462 as a relation: a folder's hash follows its `.sql` files directly inside it alone, the same beside a file of another kind or a
    /// subfolder holding none, and another where one byte of a file changes, a file is renamed, or a byte moves from one file to the next.
    #[test]
    fn a_folder_hash_follows_its_sql_files_by_name_and_bytes(
        files in btree_map("[a-z0-9_]{1,6}", vec(any::<u8>(), 1..24), 2..=4),
        other in vec(any::<u8>(), 0..24),
        flipped in 1..=u8::MAX,
    ) {
        let hashed = |files: &BTreeMap<String, Vec<u8>>| -> Result<String, TestCaseError> {
            let owner = owner("portfolio", "db")?;
            let folder = files.iter().map(|(path, bytes)| (PathBuf::from(path), bytes.clone())).collect::<BTreeMap<_, _>>();
            let extensions = BTreeSet::new();
            let steps = planned(&[Wanted { owner: &owner, spelling: "portfolio_db", extensions: &extensions, folder: Some(&folder) }], &BTreeMap::new());
            let steps = steps.map_err(|refused| TestCaseError::fail(format!("{refused:?}")))?;
            steps.into_iter().find_map(|step| if let Step::Apply { hash, .. } = step { Some(hash) } else { None }).ok_or_else(|| TestCaseError::fail("no folder applied"))
        };
        let sql = files.iter().map(|(name, bytes)| (format!("{name}.sql"), bytes.clone())).collect::<BTreeMap<_, _>>();
        let first = hashed(&sql)?;
        prop_assert!(first.len() == 64 && first.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')), "64 lowercase hex digits: {}", first);
        let mut beside = sql.clone();
        beside.insert("README.md".to_owned(), other.clone());
        beside.insert("docs/notes.md".to_owned(), other);
        prop_assert_eq!(hashed(&beside)?, first.clone(), "a file of another kind and a subfolder of none leave the hash");
        let (name, bytes) = sql.iter().next().map(|(name, bytes)| (name.clone(), bytes.clone())).ok_or_else(|| TestCaseError::fail("no file"))?;
        let mut changed = sql.clone();
        changed.insert(name.clone(), bytes.iter().enumerate().map(|(at, byte)| if at == 0 { byte ^ flipped } else { *byte }).collect());
        prop_assert_ne!(hashed(&changed)?, first.clone(), "one byte of `{}` changed", name);
        let mut renamed = sql.clone();
        renamed.remove(&name);
        renamed.insert(format!("-{name}"), bytes);
        prop_assert_ne!(hashed(&renamed)?, first.clone(), "`{}` renamed", name);
        let mut moved = sql.clone();
        let mut order = sql.keys().cloned();
        let (one, two) = (order.next().unwrap_or_default(), order.next().unwrap_or_default());
        if let Some(byte) = moved.get_mut(&one).and_then(Vec::pop) {
            moved.entry(two.clone()).or_default().insert(0, byte);
        }
        prop_assert_ne!(hashed(&moved)?, first, "a byte moved from `{}` to `{}`", one, two);
    }

    /// Decisions 278, 329, 337, 461, 462, and 463 over any shares of one instance whose databases a plan accepts: the plan refuses none, an asked
    /// share takes no `Retire` and an unasked one nothing else, each share's steps run its roles, its database, its extensions, then its folder,
    /// and a second plan over what the steps left takes nothing, since each `ALTER ROLE … PASSWORD` writes a new salt.
    #[test]
    fn a_second_plan_over_what_the_first_left_takes_nothing(shares in instance_shares()) {
        let mut hashes = BTreeMap::new();
        for (index, files) in FOLDERS.into_iter().enumerate() {
            hashes.insert(index, hash_of(files)?);
        }
        let mut roles = BTreeMap::new();
        let mut databases = BTreeMap::new();
        for (app, share) in &shares {
            let spelling = format!("{app}_db");
            let logins = [share.runtime, share.migrator];
            roles.extend(roles_of(&spelling, share).into_iter().zip(logins).filter_map(|(role, login)| Some((role, login?))));
            if let Some((comment, related, extensions)) = &share.database {
                let comment = match (*comment, share.folder) {
                    (0, _) => None,
                    (1, Some(folder)) => hashes.get(&folder).cloned(),
                    _ => Some(OTHER.to_owned()),
                };
                databases.insert(spelling, Database { comment, related: *related, extensions: extensions.iter().map(|name| (*name).to_owned()).collect() });
            }
        }
        let owners = shares.keys().map(|app| owner(app, "db")).collect::<Result<Vec<_>, Refusal>>()?;
        let asks = shares.iter().zip(&owners).filter(|((_, share), _)| share.asked).map(|((app, share), owner)| {
            let extensions = share.extensions.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<_>>();
            (owner, format!("{app}_db"), extensions, share.folder.and_then(|index| FOLDERS.get(index)).copied().map(folder))
        }).collect::<Vec<_>>();
        let wanted = asks.iter().map(|(owner, spelling, extensions, files)| Wanted { owner, spelling, extensions, folder: files.as_ref() }).collect::<Vec<_>>();
        let observe = |roles: &BTreeMap<String, Login>, databases: &BTreeMap<String, Database>| -> BTreeMap<String, Observed> {
            shares.iter().map(|(app, share)| {
                let spelling = format!("{app}_db");
                let held = roles_of(&spelling, share).into_iter().filter_map(|role| roles.get(&role).copied().map(|login| (role, login))).collect();
                let database = databases.get(&spelling).cloned();
                (spelling, Observed { roles: held, database })
            }).collect()
        };
        let first = planned(&wanted, &observe(&roles, &databases)).map_err(|refused| TestCaseError::fail(format!("refused an accepted state: {refused:?}")))?;
        for (app, share) in &shares {
            let spelling = format!("{app}_db");
            let own = roles_of(&spelling, share);
            let touches = |step: &Step| match step {
                Step::CreateRole { role } | Step::ResetPassword { role } | Step::EnableLogin { role } | Step::Retire { role } => own.contains(role),
                Step::CreateDatabase { name: database, owner: _ } | Step::CreateExtension { database, name: _ } | Step::Apply { database, files: _, hash: _ } => *database == spelling,
            };
            let rank = |step: &Step| match step {
                Step::CreateRole { .. } | Step::ResetPassword { .. } | Step::EnableLogin { .. } | Step::Retire { .. } => 0,
                Step::CreateDatabase { .. } => 1,
                Step::CreateExtension { .. } => 2,
                Step::Apply { .. } => 3,
            };
            let mine = first.iter().filter(|&step| touches(step)).collect::<Vec<_>>();
            prop_assert!(mine.is_sorted_by_key(|&step| rank(step)), "`{}` runs roles, database, extensions, folder: {:?}", spelling, mine);
            let retires = mine.iter().filter(|step| matches!(step, Step::Retire { .. })).count();
            prop_assert_eq!(retires, if share.asked { 0 } else { mine.len() }, "`{}` asked {} retires alone where unasked: {:?}", spelling, share.asked, mine);
        }
        let (roles, databases) = ran(roles, databases, &first);
        let second = planned(&wanted, &observe(&roles, &databases));
        prop_assert_eq!(second, Ok(Vec::new()), "after {:?}", first);
    }
}

// --- [STORE]

/// The instance every store case keeps its shares on, PostgreSQL's derived instance (decision 270).
fn postgres() -> Result<Name, Refusal> { Name::try_new("postgres") }

/// A share's record of these role passwords by role name.
fn share(roles: &[(&str, &str)]) -> Share { Share { secrets: roles.iter().map(|(role, text)| ((*role).to_owned(), (*text).into())).collect() } }

/// The record of `postgres` holding its password, its server's and pooler's loopback ports, and these shares by spelling, beside `valkey-cache`
/// holding its password and port and no share.
fn record(shares: Vec<(&str, Share)>) -> Result<Record, Refusal> {
    let held = Instance {
        secrets: BTreeMap::from([(Generated::Password, ONE.into())]),
        ports: BTreeMap::from([(5432, 49153), (6432, 49154)]),
        shares: shares.into_iter().map(|(spelling, share)| (spelling.to_owned(), share)).collect(),
    };
    let cache = Instance { secrets: BTreeMap::from([(Generated::Password, FIVE.into())]), ports: BTreeMap::from([(6379, 49155)]), shares: BTreeMap::new() };
    Ok(Record { instances: BTreeMap::from([(postgres()?, held), (Name::try_new("valkey-cache")?, cache)]) })
}

/// An instance's shares with each password as its text, the one form in which two compare, since a kept secret compares with nothing.
type Plain = BTreeMap<String, BTreeMap<String, String>>;

/// An instance's shares in the one form in which two compare.
fn plain(instance: &Instance) -> Plain {
    instance.shares.iter().map(|(spelling, share)| (spelling.clone(), share.secrets.iter().map(|(role, text)| (role.clone(), text.expose_secret().to_owned())).collect())).collect()
}

/// An instance's ports and own secrets with each secret as its text.
fn own(instance: &Instance) -> (BTreeMap<u16, u16>, BTreeMap<Generated, String>) {
    (instance.ports.clone(), instance.secrets.iter().map(|(secret, text)| (*secret, text.expose_secret().to_owned())).collect())
}

/// The instance `postgres` of a record, its absence a failure of the case.
fn found(record: &Record) -> Result<&Instance, Failure> { record.instances.get(&postgres()?).ok_or(Failure::Missing) }

/// Whether a password is drawn as decision 286 draws it: 32 letters and digits.
fn drawn_form(text: &str) -> bool { text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_alphanumeric()) }

/// Decisions 286, 328, 329, and 463: each asked share keeps each password its record holds and draws one for each role it lacks, a migrator
/// where its request states `structure`, and every share the record held stays with every password it held, asked or not.
#[rstest]
#[case::fresh_share_stating_no_structure(vec![], &[Asked { spelling: "shop_db", structured: false }], &[], &[("shop_db", &["shop_db"])])]
#[case::fresh_share_stating_structure(vec![], &[Asked { spelling: "portfolio_db", structured: true }], &[], &[("portfolio_db", &["portfolio_db", "portfolio_db_owner"])])]
#[case::held_share_keeps_both(
    vec![("portfolio_db", share(&[("portfolio_db", TWO), ("portfolio_db_owner", THREE)]))],
    &[Asked { spelling: "portfolio_db", structured: true }],
    &[("portfolio_db", "portfolio_db", TWO), ("portfolio_db", "portfolio_db_owner", THREE)],
    &[]
)]
#[case::structure_gained_draws_its_migrator(
    vec![("shop_db", share(&[("shop_db", TWO)]))],
    &[Asked { spelling: "shop_db", structured: true }],
    &[("shop_db", "shop_db", TWO)],
    &[("shop_db", &["shop_db_owner"])]
)]
#[case::structure_dropped_keeps_its_migrator(
    vec![("portfolio_db", share(&[("portfolio_db", TWO), ("portfolio_db_owner", THREE)]))],
    &[Asked { spelling: "portfolio_db", structured: false }],
    &[("portfolio_db", "portfolio_db", TWO), ("portfolio_db", "portfolio_db_owner", THREE)],
    &[]
)]
#[case::share_no_request_asks_stays(
    vec![("old_db", share(&[("old_db", THREE)]))],
    &[Asked { spelling: "shop_db", structured: false }],
    &[("old_db", "old_db", THREE)],
    &[("shop_db", &["shop_db"])]
)]
#[case::nothing_asked(vec![("old_db", share(&[("old_db", THREE)]))], &[], &[("old_db", "old_db", THREE)], &[])]
fn a_share_keeps_each_held_password_and_draws_each_lacked(
    #[case] held: Vec<(&str, Share)>,
    #[case] asked: &[Asked<'_>],
    #[case] kept: &[(&str, &str, &str)],
    #[case] drawn: &[(&str, &[&str])],
) -> Result<(), Failure> {
    let after = shared(&record(held)?, &postgres()?, asked, StdRng::seed_from_u64(463));
    let shares = plain(found(&after)?);
    let want = kept.iter().map(|(spelling, role, _)| (*spelling, *role)).chain(drawn.iter().flat_map(|(spelling, roles)| roles.iter().map(move |role| (*spelling, *role))));
    let got = shares.iter().flat_map(|(spelling, roles)| roles.keys().map(move |role| (spelling.as_str(), role.as_str()))).collect::<BTreeSet<_>>();
    assert_eq!(got, want.collect::<BTreeSet<_>>(), "a password for each role of each share asked or held");
    let lost = kept.iter().filter(|(spelling, role, text)| shares.get(*spelling).and_then(|roles| roles.get(*role)).map(String::as_str) != Some(*text)).collect::<Vec<_>>();
    assert!(lost.is_empty(), "each held password kept: {lost:?}");
    let fresh = drawn.iter().flat_map(|(spelling, roles)| roles.iter().map(move |role| shares.get(*spelling).and_then(|held| held.get(*role)).cloned().unwrap_or_default()));
    let fresh = fresh.collect::<Vec<_>>();
    assert!(fresh.iter().all(|text| drawn_form(text)), "each lacked password drawn as decision 286 draws it: {fresh:?}");
    let every = shares.values().flat_map(BTreeMap::values).cloned().chain([ONE, FIVE].map(str::to_owned)).collect::<BTreeSet<_>>();
    assert_eq!(every.len(), shares.values().map(BTreeMap::len).sum::<usize>() + 2, "each password its own: {shares:?}");
    Ok(())
}

/// Asked database shares by spelling: whether each states `structure`, and the runtime and migrator passwords its record holds where it holds
/// the share.
type Wants = BTreeMap<String, (bool, Option<(String, String)>)>;

/// Shares spelled `<app>_<key>` as decision 271 writes a private request's owner text, one to four, each stating `structure` or not and held or
/// not.
fn store_shares() -> impl Strategy<Value = Wants> { btree_map("[a-z][a-z0-9-]{0,5}_[a-z][a-z0-9]{0,5}", (any::<bool>(), option::of(("[A-Za-z0-9]{32}", "[A-Za-z0-9]{32}"))), 1..=4) }

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Decisions 286, 328, 329, 455, and 463, under any asked shares: each takes a password for each of its roles, each its record held kept and
    /// each it lacked drawn as 32 letters and digits, no two alike, and the instance's own password and ports and every other instance stay as
    /// they were, since a stage declares only what it decides.
    #[test]
    fn every_share_keeps_what_is_held_and_draws_what_is_lacked(wants in store_shares(), seed in any::<u64>()) {
        let held = wants.iter().filter_map(|(spelling, (structured, held))| {
            held.as_ref().map(|(runtime, migrator)| {
                let passwords = [Some((spelling.clone(), runtime.as_str())), structured.then(|| (format!("{spelling}_owner"), migrator.as_str()))].into_iter().flatten();
                (spelling.as_str(), Share { secrets: passwords.map(|(role, text)| (role, text.into())).collect() })
            })
        });
        let before = record(held.collect())?;
        let asked = wants.iter().map(|(spelling, (structured, _))| Asked { spelling, structured: *structured }).collect::<Vec<_>>();
        let after = shared(&before, &postgres()?, &asked, StdRng::seed_from_u64(seed));
        let (one, other) = (found(&after)?, found(&before)?);
        prop_assert_eq!(plain(one).keys().cloned().collect::<BTreeSet<_>>(), wants.keys().cloned().collect::<BTreeSet<_>>(), "a share of each asked spelling");
        let mut every = BTreeSet::from([ONE.to_owned(), FIVE.to_owned()]);
        for (spelling, (structured, held)) in &wants {
            let texts = plain(one).get(spelling).cloned().unwrap_or_default();
            let roles = [Some(spelling.clone()), structured.then(|| format!("{spelling}_owner"))].into_iter().flatten().collect::<BTreeSet<_>>();
            prop_assert_eq!(texts.keys().cloned().collect::<BTreeSet<_>>(), roles, "the roles of `{}`", spelling);
            let kept = held.iter().flat_map(|(runtime, migrator)| [(spelling.clone(), runtime.clone()), (format!("{spelling}_owner"), migrator.clone())]);
            let kept = kept.filter(|(role, _)| texts.contains_key(role)).collect::<BTreeMap<_, _>>();
            prop_assert!(kept.iter().all(|(role, text)| texts.get(role) == Some(text)), "`{}` keeps each held password: {:?}", spelling, texts);
            prop_assert!(texts.iter().all(|(role, text)| kept.contains_key(role) || drawn_form(text)), "`{}` draws each lacked one as decision 286 does: {:?}", spelling, texts);
            every.extend(texts.into_values());
        }
        prop_assert_eq!(every.len(), 2 + wants.values().map(|(structured, _)| if *structured { 2 } else { 1 }).sum::<usize>(), "no two passwords alike");
        prop_assert_eq!(own(one), own(other), "the instance's own ports and password");
        let cache = Name::try_new("valkey-cache")?;
        let others = |record: &Record| record.instances.get(&cache).map(|instance| (own(instance), plain(instance)));
        prop_assert_eq!(others(&after), others(&before), "every other instance");
    }
}
