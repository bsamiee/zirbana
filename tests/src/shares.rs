use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jiff::SignedDuration;
use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_planner::share::{Bound, Database, Home, Login, Observed, Row, Server, Step, Wanted, planned, sql, structure_hash};
use zirbana_types::{By, Field, Id, Name, Owner, Refusal, Subject};

// --- [CONSTANTS] -----------------------------------------------------------------------

const FREE: u64 = 12_884_901_889;

const ALONE: Bound = Bound { connections: 6, temp: 1_048_576 };

const SAMPLE: [(&str, &str); 1] = [("001_init.sql", "create table note (body text);\n")];

const SAMPLE_HASH: &str = "c8025ef1162aa14157a2ef843fd5fb01b94fdb618ac3c42fde3f9ad09f25b487";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Ask {
    app: &'static str,
    extensions: &'static [&'static str],
    folder: Option<&'static [(&'static str, &'static str)]>,
    replicas: u16,
}

const SHOP: Ask = Ask { app: "shop", extensions: &[], folder: None, replicas: 1 };

const PORTFOLIO: Ask = Ask { app: "portfolio", extensions: &["vector"], folder: Some(&SAMPLE), replicas: 1 };

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("the plan is refused: {0:?}")]
    Planned(NEVec<Refusal>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn owner(app: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: "db".parse()? }) }

fn folder(files: &[(&str, &str)]) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect() }

fn names(of: &[&str]) -> BTreeSet<String> { of.iter().map(|name| (*name).to_owned()).collect() }

fn held(owner: &str, comment: Option<&str>, related: bool, extensions: &[&str]) -> Database {
    Database { owner: owner.to_owned(), comment: comment.map(str::to_owned), related, extensions: names(extensions), public: false, granted: true, bound: Some(ALONE), work: None }
}

fn passed(ask: Ask, database: Option<Database>) -> Observed {
    let spelling = format!("{}_db", ask.app);
    let roles = iter::chain([spelling.clone()], ask.folder.map(|_| format!("{spelling}_owner")));
    Observed { roles: roles.map(|role| (role, Login::Passed)).collect(), database }
}

fn plan(asks: &[Ask], observed: Vec<(String, Observed)>, free: u64) -> Result<Result<Vec<Step>, NEVec<Refusal>>, Refusal> {
    let stated = asks.iter().map(|ask| Ok((owner(ask.app)?, format!("{}_db", ask.app), names(ask.extensions), ask.folder.map(folder)))).collect::<Result<Vec<_>, Refusal>>()?;
    let wanted = iter::zip(asks, &stated).map(|(ask, (owned, spelling, extensions, files))| Wanted {
        owner: owned,
        spelling,
        extensions,
        folder: files.as_ref(),
        replicas: ask.replicas,
        work: &[],
        senders: &[],
    });
    Ok(planned(&wanted.collect::<Vec<_>>(), &Server { free, shares: observed.into_iter().collect() }))
}

// --- [STRUCTURE]

#[rstest]
#[case::sql_files_in_byte_order_beside_files_of_other_names(
    &[("a.sql", "select 'a';\n"), ("README.md", "# notes\n"), ("9_early.sql", "select 9;\n"), ("docs/plan.md", "later\n"), ("B.sql", "select 'B';\n"), ("10_late.sql", "select 10;\n")],
    &[("10_late.sql", "select 10;\n"), ("9_early.sql", "select 9;\n"), ("B.sql", "select 'B';\n"), ("a.sql", "select 'a';\n")],
    "951b5467026b3e7a8dcdf8be83b06b47e32fe737d58a5f253bf12844ff1d9863"
)]
#[case::no_sql_file(&[("README.md", "# notes\n")], &[], "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")]
fn a_fresh_database_runs_its_sql_files_in_byte_order_under_the_hash_of_their_names_and_bytes(
    #[case] files: &'static [(&'static str, &'static str)],
    #[case] ran: &[(&str, &str)],
    #[case] hash: &str,
) -> Result<(), Refusal> {
    fn transacted(step: Step) -> Option<(Vec<(PathBuf, Vec<u8>)>, String)> {
        match step {
            Step::Apply { database: _, files, hash } => Some((files, hash)),
            Step::CreateRole { role: _ }
            | Step::ResetPassword { role: _ }
            | Step::EnableLogin { role: _ }
            | Step::Retire { role: _ }
            | Step::CreateDatabase { name: _, owner: _ }
            | Step::Own { database: _, owner: _ }
            | Step::Grant { database: _, structured: _ }
            | Step::Bound { database: _, bound: _ }
            | Step::CreateExtension { database: _, name: _ }
            | Step::Install { database: _, mover: _ }
            | Step::Queue { database: _, row: _ }
            | Step::Use { database: _, role: _ }
            | Step::Send { database: _, role: _ } => None,
        }
    }
    let ask = Ask { folder: Some(files), ..PORTFOLIO };
    let got = plan(&[ask], Vec::new(), FREE)?.map(|steps| steps.into_iter().filter_map(transacted).collect::<Vec<_>>());
    let want = ran.iter().map(|(name, text)| (PathBuf::from(name), text.as_bytes().to_vec())).collect::<Vec<_>>();
    assert_eq!(got, Ok(vec![(want, hash.to_owned())]), "one transaction over {files:?}, its comment SHA-256 over each name and bytes behind 8 big-endian bytes of length");
    Ok(())
}

#[rstest]
#[case::from_a_name_into_its_file(["a.sq", "lselect 1;", "b.sql", "select 2;"])]
#[case::across_the_boundary_of_two_files_contents(["a.sql", "select 1;s", "b.sql", "elect 2;"])]
fn bytes_moved_across_the_boundary_of_two_pieces_change_the_hash(#[case] moved: [&str; 4]) {
    let kept = ["a.sql", "select 1;", "b.sql", "select 2;"];
    assert_ne!(structure_hash(moved.map(str::as_bytes)), structure_hash(kept.map(str::as_bytes)), "{moved:?} against {kept:?}, each piece behind its length");
}

#[rstest]
#[case::sql_directly_inside("001_init.sql", true)]
#[case::sql_in_another_case("002_index.SQL", true)]
#[case::sql_in_a_subfolder("old/000_seed.sQl", true)]
#[case::notes("README.md", false)]
#[case::a_name_ending_in_sql_with_no_dot("mysql", false)]
#[case::sql_then_another_extension("001_init.sql.bak", false)]
fn a_structure_folder_s_file_is_read_where_its_name_ends_sql_in_any_case(#[case] path: &str, #[case] read: bool) {
    assert_eq!(sql(Path::new(path)), read, "`{path}`, where a file read and not applied is refused by its name");
}

#[test]
fn every_folder_the_plan_cannot_honor_is_refused_together_by_its_owner_and_path() -> Result<(), Refusal> {
    const OTHER_HASH: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
    let refused = |app: &str, field: Field, by: By| -> Result<Refusal, Refusal> { Ok(Refusal::Unhonored { subject: Subject::Owner(owner(app)?), field, by }) };
    let entry = |path: &str| Field::Entry(Box::new(("structure", path.to_owned())));
    let (commented, related, dropped) = (Ask { app: "commented", ..PORTFOLIO }, Ask { app: "related", ..PORTFOLIO }, Ask { app: "dropped", ..SHOP });
    let asks = [
        commented,
        related,
        dropped,
        Ask { app: "nested", folder: Some(&[("001_init.sql", "select 1;\n"), ("old/000_seed.sql", "select 0;\n")]), ..PORTFOLIO },
        Ask { app: "cased", folder: Some(&[("001_init.sql", "select 1;\n"), ("002_index.SQL", "select 2;\n")]), ..PORTFOLIO },
        Ask { app: "mixed", folder: Some(&[("old/000_seed.sQL", "select 0;\n")]), ..PORTFOLIO },
        SHOP,
    ];
    let observed = vec![
        ("commented_db".to_owned(), passed(commented, Some(held("commented_db_owner", Some(OTHER_HASH), false, &["vector"])))),
        ("related_db".to_owned(), passed(related, Some(held("related_db_owner", None, true, &["vector"])))),
        ("dropped_db".to_owned(), passed(dropped, Some(held("dropped_db", Some(SAMPLE_HASH), true, &[])))),
    ];
    let want = [
        refused("commented", Field::Option("structure"), By::Changed)?,
        refused("related", Field::Option("structure"), By::Changed)?,
        refused("dropped", Field::Option("structure"), By::Changed)?,
        refused("nested", entry("old/000_seed.sql"), By::Nested)?,
        refused("cased", entry("002_index.SQL"), By::Cased)?,
        refused("mixed", entry("old/000_seed.sQL"), By::Cased)?,
    ];
    let got = plan(&asks, observed, FREE)?;
    let every = got.as_ref().err().is_some_and(|refusals| refusals.len().get() == want.len() && want.iter().all(move |refusal| refusals.contains(refusal)));
    assert!(every, "each refusal once, `shop_db` refusing nothing\n  got:  {got:?}\n  want: {want:?}");
    Ok(())
}

// --- [DATABASE]

#[rstest]
#[case::structured_and_missing(
    PORTFOLIO,
    None,
    vec![
        Step::CreateDatabase { name: "portfolio_db".to_owned(), owner: "portfolio_db_owner".to_owned() },
        Step::Grant { database: "portfolio_db".to_owned(), structured: true },
        Step::Bound { database: "portfolio_db".to_owned(), bound: ALONE },
        Step::CreateExtension { database: "portfolio_db".to_owned(), name: "vector".to_owned() },
        Step::Apply { database: "portfolio_db".to_owned(), files: folder(&SAMPLE).into_iter().collect(), hash: SAMPLE_HASH.to_owned() },
    ]
)]
#[case::fresh_and_owned_by_its_runtime_role_on_gaining_structure(
    PORTFOLIO,
    Some(Database { granted: false, ..held("portfolio_db", None, false, &[]) }),
    vec![
        Step::Own { database: "portfolio_db".to_owned(), owner: "portfolio_db_owner".to_owned() },
        Step::Grant { database: "portfolio_db".to_owned(), structured: true },
        Step::CreateExtension { database: "portfolio_db".to_owned(), name: "vector".to_owned() },
        Step::Apply { database: "portfolio_db".to_owned(), files: folder(&SAMPLE).into_iter().collect(), hash: SAMPLE_HASH.to_owned() },
    ]
)]
#[case::applied_and_lacking_an_extension_asked_since(
    PORTFOLIO,
    Some(held("portfolio_db_owner", Some(SAMPLE_HASH), true, &[])),
    vec![Step::CreateExtension { database: "portfolio_db".to_owned(), name: "vector".to_owned() }]
)]
#[case::structured_with_its_runtime_role_lacking_its_grants(
    PORTFOLIO,
    Some(Database { granted: false, ..held("portfolio_db_owner", Some(SAMPLE_HASH), true, &["vector"]) }),
    vec![Step::Grant { database: "portfolio_db".to_owned(), structured: true }]
)]
#[case::unstructured_and_missing(
    SHOP,
    None,
    vec![
        Step::CreateDatabase { name: "shop_db".to_owned(), owner: "shop_db".to_owned() },
        Step::Grant { database: "shop_db".to_owned(), structured: false },
        Step::Bound { database: "shop_db".to_owned(), bound: ALONE },
    ]
)]
#[case::fresh_and_owned_by_its_migrator_on_losing_structure(
    SHOP,
    Some(held("shop_db_owner", None, false, &[])),
    vec![Step::Own { database: "shop_db".to_owned(), owner: "shop_db".to_owned() }]
)]
#[case::unstructured_with_public_holding_a_privilege(
    SHOP,
    Some(Database { public: true, ..held("shop_db", None, true, &[]) }),
    vec![Step::Grant { database: "shop_db".to_owned(), structured: false }]
)]
fn a_share_takes_what_its_database_lacks_in_order(#[case] ask: Ask, #[case] found: Option<Database>, #[case] want: Vec<Step>) -> Result<(), Refusal> {
    let context = format!("`{}_db` over {found:?}", ask.app);
    let got = plan(&[ask], vec![(format!("{}_db", ask.app), passed(ask, found))], FREE)?;
    assert_eq!(got, Ok(want), "{context}");
    Ok(())
}

// --- [ROLES]

#[test]
fn each_role_is_made_once_before_any_database_and_each_role_no_share_asks_is_retired_once() -> Result<(), Failure> {
    fn seen(roles: &[(&str, Login)], database: Option<Database>) -> Observed { Observed { roles: roles.iter().map(|(role, login)| ((*role).to_owned(), *login)).collect(), database } }
    fn role(step: &Step) -> bool {
        match step {
            Step::CreateRole { role: _ } | Step::ResetPassword { role: _ } | Step::EnableLogin { role: _ } | Step::Retire { role: _ } => true,
            Step::CreateDatabase { name: _, owner: _ }
            | Step::Own { database: _, owner: _ }
            | Step::Grant { database: _, structured: _ }
            | Step::Bound { database: _, bound: _ }
            | Step::CreateExtension { database: _, name: _ }
            | Step::Install { database: _, mover: _ }
            | Step::Queue { database: _, row: _ }
            | Step::Use { database: _, role: _ }
            | Step::Send { database: _, role: _ }
            | Step::Apply { database: _, files: _, hash: _ } => false,
        }
    }
    let (extensions, files, sender) = (BTreeSet::new(), folder(&SAMPLE), ["media_transcoded".to_owned()]);
    let jobs = |app: &str| [Row { name: format!("{app}_jobs"), stream: false, home: Home::Here(SignedDuration::from_hours(24)) }];
    let (api, inbox) = (jobs("api"), jobs("inbox"));
    let [shop, portfolio, blog, api_owner, inbox_owner] = ["shop", "portfolio", "blog", "api", "inbox"].map(owner);
    let (shop, portfolio, blog, api_owner, inbox_owner) = (shop?, portfolio?, blog?, api_owner?, inbox_owner?);
    let wanted = [
        Wanted { owner: &shop, spelling: "shop_db", extensions: &extensions, folder: None, replicas: 1, work: &[], senders: &[] },
        Wanted { owner: &portfolio, spelling: "portfolio_db", extensions: &extensions, folder: Some(&files), replicas: 1, work: &[], senders: &[] },
        Wanted { owner: &blog, spelling: "blog_db", extensions: &extensions, folder: None, replicas: 1, work: &[], senders: &[] },
        Wanted { owner: &api_owner, spelling: "api_db", extensions: &extensions, folder: None, replicas: 1, work: &api, senders: &sender },
        Wanted { owner: &inbox_owner, spelling: "inbox_db", extensions: &extensions, folder: None, replicas: 1, work: &inbox, senders: &sender },
    ];
    let observed = [
        ("shop_db", seen(&[("shop_db", Login::Retired), ("shop_db_owner", Login::Passed), ("shop_db_mover", Login::Refused)], None)),
        ("portfolio_db", seen(&[("portfolio_db", Login::Passed), ("portfolio_db_owner", Login::Refused)], None)),
        ("old_db", seen(&[("old_db", Login::Refused), ("old_db_owner", Login::Retired)], None)),
        ("api_db", seen(&[("api_db", Login::Passed)], None)),
        ("inbox_db", seen(&[("inbox_db", Login::Passed), ("inbox_db_mover", Login::Retired)], None)),
    ];
    let got = planned(&wanted, &Server { free: FREE, shares: observed.into_iter().map(|(spelling, roles)| (spelling.to_owned(), roles)).collect() }).map_err(Failure::Planned)?;
    let want = [
        Step::CreateRole { role: "api_db_mover".to_owned() },
        Step::CreateRole { role: "blog_db".to_owned() },
        Step::CreateRole { role: "media_transcoded".to_owned() },
        Step::EnableLogin { role: "inbox_db_mover".to_owned() },
        Step::Retire { role: "old_db".to_owned() },
        Step::ResetPassword { role: "portfolio_db_owner".to_owned() },
        Step::EnableLogin { role: "shop_db".to_owned() },
        Step::Retire { role: "shop_db_mover".to_owned() },
        Step::Retire { role: "shop_db_owner".to_owned() },
    ];
    let roles = got.iter().filter(|step| role(step)).collect::<Vec<_>>();
    let first = got.iter().position(|step| !role(step));
    assert!(roles.len() == want.len() && want.iter().all(|step| roles.contains(&step)), "each role step once\n  got:  {roles:?}\n  want: {want:?}");
    assert!(first.is_some_and(|at| at == roles.len()), "every role step before the first database step: {got:?}");
    Ok(())
}

// --- [BOUNDS]

#[rstest]
#[case::one_byte_past_half(&[1], FREE, None, &[(6, 1_048_576)])]
#[case::exactly_half(&[1], FREE - 1, None, &[(6, 524_288)])]
#[case::past_what_temp_file_limit_holds(&[1], u64::MAX, None, &[(6, 1_073_741_824)])]
#[case::replicas_of_each_share(&[3, 0], FREE, None, &[(14, 262_144), (2, 262_144)])]
#[case::its_own_held(&[1], FREE, Some(ALONE), &[])]
fn a_runtime_role_takes_its_connections_and_a_power_of_two_their_sum_keeps_under_half_the_free_volume(
    #[case] replicas: &[u16],
    #[case] free: u64,
    #[case] found: Option<Bound>,
    #[case] want: &[(i32, i32)],
) -> Result<(), Refusal> {
    let apps = ["shop", "blog"];
    let asks = iter::zip(apps, replicas).map(|(app, copies)| Ask { app, replicas: *copies, ..SHOP }).collect::<Vec<_>>();
    let observed = asks.iter().map(|ask| (format!("{}_db", ask.app), passed(*ask, Some(Database { bound: found, ..held(&format!("{}_db", ask.app), None, true, &[]) })))).collect();
    let got = plan(&asks, observed, free)?;
    let want = iter::zip(apps, want).map(|(app, (connections, temp))| Step::Bound { database: format!("{app}_db"), bound: Bound { connections: *connections, temp: *temp } }).collect::<Vec<_>>();
    assert_eq!(got, Ok(want), "replicas {replicas:?} over {free} bytes free, holding {found:?}");
    Ok(())
}
