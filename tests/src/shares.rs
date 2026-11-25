//! Database shares (slice S7 of `docs/research/phase-06-plan.md`): a request's structure folder resolved against its app's folder, the steps a
//! plan takes for each database share over what a driver observed of its roles and its database, the folder those steps apply and the hash its
//! database's comment holds, and the password each role keeps in the store's record, written before the slice's code from decisions 277, 278,
//! 286, 328 to 330, 337, 461 to 463, 546, and 549 to 551 of `DESIGN.md` section 16 as amended on 2026-11-25.
//!
//! Interface these tests are written against:
//! - `zirbana_resolver::ShareKind::Database { extensions: BTreeSet<String>, structure: Option<zirbana_catalog::Structure> }`, its `folder` the
//!   request's folder joined to its app's source folder, or to the definition file's for a source that names none, read here by its components
//!   with each `.` dropped, and its `allow` as stated
//! - `zirbana_planner::share::Wanted<'wanted> { owner: &'wanted Owner, spelling: &'wanted str, extensions: &'wanted BTreeSet<String>, folder:
//!   Option<&'wanted BTreeMap<PathBuf, Vec<u8>>>, replicas: u16 }`: a database share a request wants, by its spelling inside PostgreSQL
//!   (decision 271), where the request states `structure` every file under its folder by its path relative to the folder, as the binary read
//!   it, and the replicas of the processes that reach it, each holding one pool of decision 306's four connections
//! - `zirbana_planner::share::Server { free: u64, shares: BTreeMap<String, Observed> }`: what a driver observed of one server, the bytes free on
//!   the volume of its data and each share by spelling
//! - `zirbana_planner::share::Observed { roles: BTreeMap<String, Login>, database: Option<Database> }`, deriving `Debug`, `Clone`, and
//!   `Default`: each role of a share `pg_roles` holds by its name, and its database where `pg_database` holds one (decision 277)
//! - `zirbana_planner::share::Login::{Passed, Refused, Retired}`, deriving `Debug`, `Clone`, `PartialEq`, and `Eq`: a role that logs in with its
//!   record's password, one refused on its password, and one `pg_roles` holds with no `rolcanlogin` (decision 461)
//! - `zirbana_planner::share::Database { owner: String, comment: Option<String>, related: bool, extensions: BTreeSet<String>, public: bool,
//!   granted: bool, bound: Option<Bound> }`, deriving `Debug`, `Clone`, and `Default`: `datdba`'s role, the comment `shobj_description` reads,
//!   whether any relation no extension made sits in its schemas, `pg_extension` of it, whether `PUBLIC` holds a privilege on it, whether its
//!   runtime role holds what decisions 329 and 330 grant it from its migrator (decisions 462 and 550), and its runtime role's bound where the
//!   role holds a `CONNECTION LIMIT` and the database sets it a `temp_file_limit` beside an `idle_in_transaction_session_timeout` of `'1min'`
//! - `zirbana_planner::share::Bound { connections: i32, temp: i32 }`, deriving `Debug`, `Clone`, `Copy`, `PartialEq`, and `Eq`: a runtime
//!   role's `CONNECTION LIMIT` and its `temp_file_limit` in kB (decision 566)
//! - `zirbana_planner::share::Step`, deriving `Debug`, `Clone`, `PartialEq`, and `Eq`, with `CreateRole { role }`, `ResetPassword { role }`,
//!   `EnableLogin { role }`, carried out as `ALTER ROLE … LOGIN PASSWORD` (461), `Retire { role }`, `CreateDatabase { name, owner }`, `Own {
//!   database, owner }` (551), `Grant { database, owner }` (550), `CreateExtension { database, name }`, each field a `String`, `Bound {
//!   database: String, bound: Bound }`, the bounds of the runtime role of its name in it (566), and `Apply {
//!   database: String, files: Vec<(PathBuf, Vec<u8>)>, hash: String }`, the folder's transaction ending with its comment
//! - `zirbana_planner::share::planned(wanted: &[Wanted<'_>], observed: &Server) -> Result<Vec<Step>, NEVec<Refusal>>`: the steps of one
//!   instance's database shares, `observed` holding each share its record holds or a request wants by spelling, a spelling it lacks read as
//!   nothing observed, every refusal reported together
//! - `zirbana_store::Asked<'asked> { spelling: &'asked str, holds: Holds }`, `zirbana_store::Share { secrets: BTreeMap<String,
//!   SecretString> }`, which holds no hash (decision 462), and `zirbana_store::shared<R: CryptoRng>(record: &Record, instance: &Name, asked:
//!   &[Asked<'_>], random: R) -> Record`
//!
//! A share's roles are `<spelling>` and, where its request states `structure`, its migrator `<spelling>_owner` (decisions 328 and 329). Steps of
//! one share run in the order of what each needs: its roles, its database and its owner, its grants, its runtime role's bounds, its extensions,
//! its folder, each kind in byte order of its names (rule 11 of `STANDARD.md` section 02). A runtime role's `CONNECTION LIMIT` is its replicas
//! times four and two more, and its `temp_file_limit` one per process that keeps the product with that limit, summed over every asked share's
//! runtime role, under half the free volume (decision 566); the engine takes the largest power of two in kB below that quotient, so a volume
//! whose free bytes move between two plans by less than half leaves each bound held, and no `temp_file_limit` past 2^30 kB, under
//! PostgreSQL's `INT_MAX`. Constants the code chose: `Field::Structure`, `CHANGED`, `NESTED`, and `CASED`, the
//! words of a refused folder and of a file of it no transaction runs, named by its path (decision 337 and open rows 202 and 203 as settled on
//! 2026-11-25), and `FRAMED`, the hash under one framing of decision 462's "by name and bytes". Tested live in
//! `live-tests/tests/database_share_holds_its_grants.rs`, described in this suite's report: each statement of decisions 277, 329, and 330 read
//! back, each login outcome through `PgBouncer`, a retired role refused, and the connection of decision 546 under each `PG*` variable. This
//! file reads as it does once it sits at `tests/src/shares.rs` with `mod shares;` in `tests/src/lib.rs`.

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

/// Word of a folder whose hash differs from the one its database's comment holds, or a database holding a relation and no comment, refused
/// until step 04 builds the diff tool (decisions 337 and 462); no decision spells it.
const CHANGED: By = By::Changed;

/// Word of a `.sql` file inside a subfolder of a folder, refused at planning by its path (decision 337); no decision spells it.
const NESTED: By = By::Nested;

/// Word of a file whose name ends `.sql` in another case, refused by its path so no SQL is skipped in silence (open row 203, settled on
/// 2026-11-25); no decision spells it.
const CASED: By = By::Cased;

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

/// The free bytes of every plan's volume but where a case states another: 12 GiB and one byte.
const FREE: u64 = 12_884_901_889;

/// The bound of one share's runtime role of one replica alone under `FREE`: 1 × 4 + 2 connections, and 12 GiB / 2 / 6 = 1 GiB per process,
/// 2^20 kB, a power of two, its six processes holding 6 GiB, half a byte under half of `FREE`.
const ALONE: Bound = Bound { connections: 6, temp: 1_048_576 };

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
    #[error("the plan applies no folder")]
    Unapplied,
    #[error("a generated folder holds fewer than two files")]
    Unfilled,
}

/// The files and the hash of a folder's transaction, where a step is one.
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

/// One request's database share as a row states it: its owner's app and key, its spelling, its extensions, the files of its folder where it
/// states `structure`, and the replicas of the processes that reach it.
#[derive(Debug, Clone, Copy)]
struct Ask {
    app: &'static str,
    key: &'static str,
    spelling: &'static str,
    extensions: &'static [&'static str],
    folder: Option<&'static [(&'static str, &'static str)]>,
    replicas: u16,
}

/// `shop.db`, a request stating no `structure`.
const SHOP: Ask = Ask { app: "shop", key: "db", spelling: "shop_db", extensions: &[], folder: None, replicas: 1 };

/// `portfolio.db`, a request stating `vector` and the folder `SAMPLE`.
const PORTFOLIO: Ask = Ask { app: "portfolio", key: "db", spelling: "portfolio_db", extensions: &["vector"], folder: Some(&SAMPLE), replicas: 1 };

/// A request's owner by its app and key.
fn owner(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? }) }

/// A folder's files by their paths relative to it.
fn folder(files: &[(&str, &str)]) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect() }

/// A set of names.
fn names(of: &[&str]) -> BTreeSet<String> { of.iter().map(|name| (*name).to_owned()).collect() }

/// What a driver observed of one share: these roles and this database.
fn seen(roles: Vec<(&str, Login)>, database: Option<Database>) -> Observed { Observed { roles: roles.into_iter().map(|(role, login)| (role.to_owned(), login)).collect(), database } }

/// A database `pg_database` holds under this owner, with this comment, a relation or none, and these extensions, its grants as decisions 277,
/// 329, and 330 give them, and its runtime role bounded as one share alone under `FREE`.
fn held(owner: &str, comment: Option<&str>, related: bool, extensions: &[&str]) -> Database {
    Database { owner: owner.to_owned(), comment: comment.map(str::to_owned), related, extensions: names(extensions), public: false, granted: true, bound: Some(ALONE), work: None }
}

/// What a driver observed of a share whose every role logs in, over this database.
fn passed(ask: Ask, database: Option<Database>) -> Observed {
    let roles = [Some(ask.spelling.to_owned()), ask.folder.map(|_| format!("{}_owner", ask.spelling))];
    Observed { roles: roles.into_iter().flatten().map(|role| (role, Login::Passed)).collect(), database }
}

/// The steps of these requests over what was observed of each spelling, on a volume of `FREE` bytes free.
fn plan_of(asks: &[Ask], observed: Vec<(&str, Observed)>) -> Result<Result<Vec<Step>, NEVec<Refusal>>, Refusal> { plan_free(asks, observed, FREE) }

/// The steps of these requests over what was observed of each spelling, on a volume of `free` bytes free.
fn plan_free(asks: &[Ask], observed: Vec<(&str, Observed)>, free: u64) -> Result<Result<Vec<Step>, NEVec<Refusal>>, Refusal> {
    let owned = asks.iter().map(|ask| Ok((owner(ask.app, ask.key)?, names(ask.extensions), ask.folder.map(folder)))).collect::<Result<Vec<_>, Refusal>>()?;
    let wanted = iter::zip(asks, &owned)
        .map(|(ask, (owner, extensions, files))| Wanted { owner, spelling: ask.spelling, extensions, folder: files.as_ref(), replicas: ask.replicas, work: &[], senders: &[] })
        .collect::<Vec<_>>();
    Ok(planned(&wanted, &Server { free, shares: observed.into_iter().map(|(spelling, seen)| (spelling.to_owned(), seen)).collect() }))
}

/// A folder's field of this request refused by this word.
fn refused(ask: Ask, by: By) -> Result<Refusal, Refusal> { Ok(Refusal::Unhonored { subject: Subject::Owner(owner(ask.app, ask.key)?), field: Field::Structure, by }) }

/// A file of this request's folder, by its path inside the folder, refused by this word.
fn refused_file(ask: Ask, path: &str, by: By) -> Result<Refusal, Refusal> { Ok(Refusal::Unhonored { subject: Subject::Owner(owner(ask.app, ask.key)?), field: Field::Sql(path.to_owned()), by }) }

/// `CREATE ROLE "<role>" LOGIN PASSWORD`.
fn create_role(role: &str) -> Step { Step::CreateRole { role: role.to_owned() } }

/// `ALTER ROLE "<role>" PASSWORD`, which the plan reports.
fn reset_password(role: &str) -> Step { Step::ResetPassword { role: role.to_owned() } }

/// `ALTER ROLE "<role>" LOGIN PASSWORD`.
fn enable_login(role: &str) -> Step { Step::EnableLogin { role: role.to_owned() } }

/// `ALTER ROLE "<role>" NOLOGIN`.
fn retire(role: &str) -> Step { Step::Retire { role: role.to_owned() } }

/// `CREATE DATABASE "<name>" OWNER "<owner>"`, which leaves `PUBLIC` its `CONNECT` and `TEMPORARY` until its grants.
fn create_database(name: &str, owner: &str) -> Step { Step::CreateDatabase { name: name.to_owned(), owner: owner.to_owned() } }

/// `ALTER DATABASE "<database>" OWNER TO "<owner>"`.
fn owned(database: &str, owner: &str) -> Step { Step::Own { database: database.to_owned(), owner: owner.to_owned() } }

/// The grants and default privileges decisions 277, 329, and 330 state for a database under this owner, taken again.
fn grant(database: &str, owner: &str) -> Step { Step::Grant { database: database.to_owned(), owner: owner.to_owned() } }

/// `ALTER ROLE "<database>" CONNECTION LIMIT`, and its `idle_in_transaction_session_timeout` and `temp_file_limit` in its database.
fn bound(database: &str, connections: i32, temp: i32) -> Step { Step::Bound { database: database.to_owned(), bound: Bound { connections, temp } } }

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
            ShareKind::Database { extensions, structure, work: _, senders: _ } => Some((extensions, structure)),
            ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => None,
        })
        .collect())
}

/// A path by its components with each `.` dropped, so `./a/./b` and `a/b` read alike and `a/../b` does not.
fn components(path: &Path) -> Vec<OsString> { path.components().filter(|part| *part != Component::CurDir).map(|part| part.as_os_str().to_owned()).collect() }

/// Decisions 337, 420, and 461 with the plan's S7 row and open row 202 as settled on 2026-11-25: a request's `structure` reaches its resolved
/// share, its folder joined to the folder of its app's source and its hazards as stated, in its word form and its fields form, on each base
/// whose source names a folder, a file server's built folder taking its base's, and from the definition file's folder for an image and a .NET
/// project, which name none.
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

/// Decision 549: a structure folder its app's folder takes outside itself, through a `..` of the app's own folder, is refused at resolve by the
/// folder it joins to.
#[test]
fn a_structure_folder_an_apps_folder_takes_outside_is_refused() -> Result<(), Failure> {
    let text = document(r#"{"node":{"folder":"../outside"}}"#, r#"{"structure":"./sql"}"#);
    let got = resolved(&checked(&text)?.map_err(Failure::Every)?, Os::Linux).map(|_| ());
    assert_eq!(got, Err(NEVec::new(Refusal::Value { rule: Rule::Folder, found: "../outside/./sql".to_owned() })), "{text}");
    Ok(())
}

/// Decision 549: a folder inside its app's folder is kept as written, through `.` and its own folders alike.
#[rstest]
#[case::its_own_name("sql")]
#[case::from_here("./sql")]
#[case::folders_down_through_here("db/./schema/v1")]
fn a_folder_inside_its_apps_folder_is_kept(#[case] folder: &str) -> Result<(), Refusal> {
    assert_eq!(Folder::try_from(PathBuf::from(folder))?.as_os_str(), folder, "decision 549: {folder}");
    Ok(())
}

/// Decision 549: a folder from `/`, above its app's folder, or through `..` anywhere, is refused as written.
#[rstest]
#[case::from_the_root("/srv/sql")]
#[case::above_its_app("../sql")]
#[case::parent_alone("..")]
#[case::through_a_parent_inside("sql/../schema")]
fn a_folder_outside_its_apps_folder_is_refused_as_written(#[case] folder: &str) {
    assert_eq!(Folder::try_from(PathBuf::from(folder)), Err(Refusal::Value { rule: Rule::Folder, found: folder.to_owned() }), "decision 549: {folder}");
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
    let got = plan_of(&[ask], vec![(ask.spelling, passed(ask, Some(held("portfolio_db_owner", None, false, &["vector"]))))])?;
    let got = got.map(|steps| steps.into_iter().filter_map(transacted).map(|(ran, _)| ran).collect::<Vec<_>>());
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
    let got = got.map(|steps| steps.into_iter().filter_map(transacted).map(|(_, written)| written).collect::<Vec<_>>());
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
        Ok(steps.into_iter().filter_map(transacted).map(|(_, written)| written).collect())
    };
    let (one, two) = (hash(&[("a.sql", "select 1;b.sqlselect 2;")])?, hash(&[("a.sql", "select 1;"), ("b.sql", "select 2;")])?);
    assert!(one.len() == 1 && two.len() == 1 && one != two, "one hash each, apart: {one:?} and {two:?}");
    Ok(())
}

/// Decision 337 and open row 203 as settled on 2026-11-25: a `.sql` file inside a subfolder of a folder, at any depth, and a file whose name ends
/// `.sql` in another case, are each refused at planning by their path, over a fresh database and over one its comment matches alike, since no
/// transaction would run them and they would be skipped in silence.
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

/// Decisions 277, 328 to 330, 462, 550, and 551: a share whose roles log in takes, over its observed database, what its database lacks: a
/// database missing is made under its owner, the migrator where the request states `structure`, a fresh one under another owner is given to its
/// owner, a structured one whose runtime role lacks its grants or any one on which `PUBLIC` holds a privilege takes its grants again, an
/// extension `pg_extension` lacks is created and none dropped, and a folder applies to a database made fresh or to one holding no comment and no
/// relation, a failed folder's; a database whose comment matches takes nothing, holding a relation or none.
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

/// Decisions 337 and 462, each half of "no comment and no relation" deciding alone: a database whose comment differs from its folder's hash,
/// one holding a relation and no comment, and one whose request dropped `structure` while its comment stays, are refused by the request's
/// owner, and none takes a step.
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

/// Decisions 328, 329, 461, 463, and 551: each role of a share takes what its login lacks, made where `pg_roles` lacks it, its password reset
/// where its login is refused, its login enabled where it is retired and its share asked again, and nothing where it logs in, and a migrator no
/// `structure` wants is retired where it can still log in.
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
        grant("portfolio_db", "portfolio_db_owner"),
        bound("portfolio_db", 6, 1_048_576),
        create_extension("portfolio_db", "vector"),
        apply("portfolio_db", &SAMPLE, FRAMED),
    ];
    assert_eq!(got, Ok(want), "a fresh structured share");
    Ok(())
}

// --- [BOUNDS]

/// Decision 566: a runtime role whose database holds no bound or another takes the one its share's replicas and the free volume give, and one
/// holding it takes nothing, under a free volume moved by less than half as under the same; its migrator takes none and counts for none.
#[rstest]
#[case::none_held(None, FREE, vec![bound("shop_db", 6, 1_048_576)])]
#[case::another_limit_held(Some(Bound { connections: 4, ..ALONE }), FREE, vec![bound("shop_db", 6, 1_048_576)])]
#[case::a_larger_temporary_limit_held(Some(Bound { temp: 2_097_152, ..ALONE }), FREE, vec![bound("shop_db", 6, 1_048_576)])]
#[case::its_own_held(Some(ALONE), FREE, vec![])]
#[case::its_own_held_over_4_kib_more_free(Some(ALONE), FREE + 4096, vec![])]
#[case::its_own_held_over_a_volume_nearly_twice_as_free(Some(ALONE), 2 * FREE - 2, vec![])]
// 6 GiB and one byte: 6 GiB / 2 / 6 is 2^19 kB.
#[case::its_own_held_over_half_the_free_volume(Some(ALONE), 6_442_450_945, vec![bound("shop_db", 6, 524_288)])]
// 24 GiB and two bytes: 24 GiB and a byte / 2 / 6 is 2^21 kB and a fraction.
#[case::its_own_held_over_twice_the_free_volume(Some(ALONE), 2 * FREE, vec![bound("shop_db", 6, 2_097_152)])]
// One byte free leaves no kB a process may write.
#[case::a_volume_of_one_free_byte(Some(ALONE), 1, vec![bound("shop_db", 6, 0)])]
// 2^64 − 1 bytes give 1.5 × 10^15 kB per process, which the engine caps at 2^30 kB, the largest power of two under `INT_MAX`.
#[case::a_volume_past_what_temp_file_limit_holds(Some(ALONE), u64::MAX, vec![bound("shop_db", 6, 1_073_741_824)])]
fn a_runtime_role_takes_the_bound_its_replicas_and_the_free_volume_give(#[case] held_bound: Option<Bound>, #[case] free: u64, #[case] want: Vec<Step>) -> Result<(), Refusal> {
    let database = Database { bound: held_bound, ..held("shop_db", None, true, &[]) };
    let got = plan_free(&[SHOP], vec![("shop_db", passed(SHOP, Some(database)))], free)?;
    assert_eq!(got, Ok(want), "`shop_db` holding {held_bound:?} over {free} bytes free");
    Ok(())
}

/// Decision 566 across shares: each runtime role's `CONNECTION LIMIT` follows its own replicas, and every role takes one `temp_file_limit` per
/// process whose product with the sum of their limits stays under half the free volume, a share no request asks counting for none.
#[rstest]
// 3 × 4 + 2 = 14 and 0 × 4 + 2 = 2, 16 in all: 12 GiB / 2 / 16 is 393,216 kB, whose largest power of two below is 2^18.
// One share of six connections: 2^20 kB, where the retired share counted would halve it.
#[case::one_share_beside_a_retired_one(&[SHOP], vec![bound("shop_db", 6, 1_048_576)])]
#[case::replicas_of_each_share(&[Ask { replicas: 3, ..SHOP }, Ask { app: "blog", spelling: "blog_db", replicas: 0, ..SHOP }], vec![bound("shop_db", 14, 262_144), bound("blog_db", 2, 262_144)])]
// 65,535 × 4 + 2 = 262,142 connections, under `INT_MAX`: 12 GiB / 2 / 262,142 is 24 kB, whose largest power of two below is 16.
#[case::the_most_replicas_one_share_holds(&[Ask { replicas: u16::MAX, ..SHOP }], vec![bound("shop_db", 262_142, 16)])]
fn every_asked_runtime_role_shares_half_the_free_volume(#[case] asks: &[Ask], #[case] want: Vec<Step>) -> Result<(), Refusal> {
    let observed = asks.iter().map(|ask| (ask.spelling, passed(*ask, Some(Database { bound: None, ..held(ask.spelling, None, true, &[]) }))));
    let with_retired = iter::chain(observed, [("old_db", seen(vec![("old_db", Login::Retired)], Some(held("old_db", None, true, &[]))))]).collect();
    let got = plan_of(asks, with_retired)?;
    assert_steps(&got, &want, &format!("{asks:?} beside a retired `old_db`"));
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
    let got = plan_of(&[], vec![("old_db", seen(roles, Some(held("old_db_owner", Some(FRAMED), true, &["vector"]))))])?;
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
            ("shop_db", seen(vec![("shop_db", Login::Retired)], Some(held("shop_db", None, true, &[])))),
            ("portfolio_db", seen(vec![("portfolio_db", Login::Passed), ("portfolio_db_owner", Login::Passed)], Some(held("portfolio_db_owner", Some(FRAMED), true, &["vector"])))),
            ("old_db", seen(vec![("old_db", Login::Passed)], Some(held("old_db", None, true, &[])))),
        ],
    )?;
    // Three asked runtime roles of six connections each, 18 in all: 12 GiB / 2 / 18 is 349,525 kB, whose largest power of two below is 2^18.
    let bounded = [bound("shop_db", 6, 262_144), bound("portfolio_db", 6, 262_144), bound("blog_db", 6, 262_144)];
    let want = iter::chain([enable_login("shop_db"), retire("old_db"), create_role("blog_db"), create_database("blog_db", "blog_db"), grant("blog_db", "blog_db")], bounded).collect::<Vec<_>>();
    assert_steps(&got, &want, "four shares of one instance");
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

    /// Decision 462 as a relation: a folder's hash follows its `.sql` files directly inside it alone, the same beside a file of another kind or a
    /// subfolder holding none, and another where one byte of a file changes, a file is renamed, or a byte moves from one file to the next.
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

    /// Decisions 278, 329, 337, 461 to 463, 550, 551, and 566 over any shares of one instance whose databases a plan accepts: the plan refuses
    /// none, an asked share retires its migrator alone where it states no `structure` and an unasked one takes nothing but `Retire`, each share's
    /// steps run its roles, its database and owner, its grants, its runtime role's bounds, its extensions, then its folder, and a second plan
    /// over what the steps left takes nothing, since each `ALTER ROLE … PASSWORD` writes a new salt.
    ///
    /// Each share is spelled `<app>_db`: whether a request asks it, the folder it states, `SAMPLE`, one file making a table, or one holding no
    /// `.sql` file, its extensions, the logins of its runtime role and of its migrator, and its database: which comment, none, its folder's hash,
    /// or `OTHER`, whether a relation sits in it, its extensions, whether its migrator owns it, whether `PUBLIC` holds a privilege on it, and
    /// whether its runtime role holds its grants, and whether it holds a bound no plan gives, an asked share's database one a plan accepts.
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
            // Whom a step is of, by role or by database, and its rank among a share's steps.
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
        // What a server holds once the steps ran: each role a step touched logging in with its record's password and each retired one refused,
        // each folder leaving its hash and a relation where it applied a file.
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
                // No share of these cases names a queue, so none takes a step of the work schema.
                Step::Install { database: _, mover: _ } | Step::Queue { database: _, row: _ } | Step::Use { database: _, role: _ } | Step::Send { database: _, role: _ } => {}
            }
        }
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
    assert!(fresh.iter().all(|text| text.is_some_and(|text| drawn_form(text))), "each lacked password drawn as decision 286 draws it: {fresh:?}");
    let every = shares.values().flat_map(BTreeMap::values).cloned().chain([ONE, FIVE].map(str::to_owned)).collect::<BTreeSet<_>>();
    assert_eq!(every.len(), shares.values().map(BTreeMap::len).sum::<usize>() + 2, "each password its own: {shares:?}");
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Decisions 286, 328, 329, 455, and 463, under any asked shares: each takes a password for each of its roles, each its record held kept and
    /// each it lacked drawn as 32 letters and digits, no two alike, and the instance's own password and ports and every other instance stay as
    /// they were, since a stage declares only what it decides.
    ///
    /// Shares are spelled `<app>_<key>` as decision 271 writes a private request's owner text, one to four, each stating `structure` or not, and
    /// held with its runtime and migrator passwords or not.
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
