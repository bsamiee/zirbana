use core::{error::Error, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::{Either, Itertools};
use rstest::rstest;
use secrecy::SecretString;
use zirbana_docker::{Docker, Host, Namespace, Project};
use zirbana_postgres::databases::{Acquisition, Claim, Database, DatabaseChange, LiveState, Refusal, Retirement, SchemaState, Subject, TempFileLimit};
use zirbana_postgres::docker::Evaluation;
use zirbana_postgres::installation::{MAX_IDENTIFIER_LENGTH, RoleNames};
use zirbana_postgres::roles::connection_limits::Capacity;
use zirbana_postgres::roles::{Client, IssuedLogin, LoginSpec, LoginState, Principal, Role, RoleChange, RoleUse};
use zirbana_postgres::schema::{Declaration, Desired};
use zirbana_postgres::{DatabaseSpec, Demand, PostgresError, ServerSpec};

use super::fixtures::{database_spec, observed_server, role_names, sql_files};

// --- [FIXTURES] ------------------------------------------------------------------------

fn request<'spec>(databases: Vec<DatabaseSpec<'spec>>, password: &'spec SecretString) -> ServerSpec<'spec> {
    let credentials = databases.iter().flat_map(|database| database.roles.iter()).map(|role| (role, password)).collect();
    ServerSpec { databases, credentials, .. }
}

const fn sender(role: &str) -> LoginSpec<'_> { LoginSpec { role, direct_connections: 1, pooled_clients: BTreeMap::new(), .. } }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_plan_names_what_each_database_and_login_lacks_and_goes_on_with_the_others() -> Result<(), Box<dyn Error>> {
    let docker = Docker::connect(Host::socket(Path::new("/nowhere/docker.sock")))?.project(&Project::new(Namespace::new("tests"), "shop"), NonZero::<usize>::MIN);
    let image = format!("registry.invalid/postgres@sha256:{}", "0".repeat(64)).parse()?;
    let evaluation = Evaluation { docker: &docker, image: &image };
    let [usual, below, upper] = ["init.sql", "archive/init.sql", "init.SQL"].map(|path| sql_files(&[(path, "select 1;")]));
    let [sound, kept, lost, gaining, losing, nested, cased, gone] = ["sound", "kept", "lost", "gaining", "losing", "nested", "cased", "gone"].map(role_names);
    let [adopted, read, bare, foreign, twice, claimed, vain, used, distant] = ["adopted", "read", "bare", "foreign", "twice", "claimed", "vain", "used", "distant"].map(role_names);
    let long = RoleNames { owner: "o".repeat(MAX_IDENTIFIER_LENGTH + 1), ..role_names("long") };
    let filled = |names, schema| DatabaseSpec { schema: Some(schema), ..database_spec(names) };
    let declaring = |names, files| filled(names, Desired::Declared { declaration: Declaration { files, allowed_hazards: const { &BTreeSet::new() }, .. }, evaluation });
    let acquired = |names, acquisition| DatabaseSpec { acquisition, ..database_spec(names) };
    let usable = [database_spec(&sound), filled(&kept, Desired::Unchanged), filled(&lost, Desired::Restored)];
    let unfit = [declaring(&gaining, &usual), database_spec(&losing), declaring(&nested, &below), declaring(&cased, &upper), filled(&gone, Desired::Unchanged)];
    let acquired = [acquired(&adopted, Acquisition::Adopt), acquired(&read, Acquisition::Read), acquired(&used, Acquisition::Adopt), acquired(&distant, Acquisition::Adopt)];
    let named = [&bare, &foreign, &long, &twice, &twice, &claimed, &vain].map(database_spec);

    let password = SecretString::from("drawn");
    let login = |user, principal, database| IssuedLogin { user, principal, password: &password, database };
    let client = |user| Client { login: login(user, Principal::Viewer(&sound), "sound"), reader: None, demand: Demand::default() };
    let recorded = [("moved".to_owned(), role_names("moved"))];
    let mut spec = ServerSpec {
        logins: vec![sender("courier"), LoginSpec { pooled_clients: [("moved", 1)].into(), ..sender("mover") }],
        issued: vec![login("claimed_next", Principal::Role("claimed"), "claimed"), login("vain", Principal::Role("vain"), "vain")],
        clients: vec![client("guest"), client("visitor"), Client { login: login("editing", Principal::Editor(&sound), "sound"), ..client("editing") }],
        recorded: &recorded,
        ..request([&usable[..], &unfit, &acquired, &named].concat(), &password)
    };
    spec.credentials.remove(bare.reader.as_str());
    spec.credentials.insert("mover", &password);

    let held = |owner: &str, schema| Database { owner: owner.to_owned(), schema, ..Database::default() };
    let owned = |owner: &str, is_represented| Database { owners: [(owner.to_owned(), is_represented)].into(), ..held(owner, SchemaState::Unmanaged) };
    let earlier = SchemaState::Applied(["earlier".to_owned()].into());
    let databases = [
        ("gaining", held("gaining", SchemaState::Unmanaged)),
        ("losing", held("losing", earlier.clone())),
        ("kept", held("kept", earlier)),
        ("used", owned("former", true)),
        ("distant", owned("supplier", false)),
    ];
    let uses = vec![RoleUse::Superuser, RoleUse::Owner("ledger".to_owned())];
    let foreign = |role: &str, uses| Refusal::ForeignRole { role: role.to_owned(), uses };
    let taken = ["foreign", "claimed_next", "guest", "mover"].map(|role| (role, Vec::new())).into_iter().chain([("used", uses.clone())]);
    let taken = taken.chain([(sound.editor.as_str(), Vec::new())]);
    let roles = taken.map(|(role, uses)| (role.to_owned(), Err(foreign(role, uses)))).collect();
    let databases = databases.map(|(name, database)| (name.to_owned(), database)).into();
    let observed = LiveState { databases, roles, ..observed_server(1_000) };
    let plan = spec.plan(observed, NonZero::<usize>::MIN);

    assert_eq!(
        (plan.databases.keys().copied().collect::<Vec<_>>(), plan.created().collect::<Vec<_>>()),
        (vec!["kept", "lost", "sound"], vec!["lost", "sound"]),
        "databases that go on, one of which an archive fills"
    );
    let owners = plan.roles.keys().filter_map(|role| role.split('_').next()).dedup().collect::<Vec<_>>();
    assert_eq!((owners, plan.logins.into_keys().collect::<Vec<_>>()), (vec!["kept", "lost", "sound"], vec!["visitor"]), "databases whose roles change, and logins that go on");
    let refused = plan.refused.into_values().map(|failure| if let PostgresError::Refusal { subject, reason } = failure { Ok((subject, reason)) } else { Err(failure) });
    let databases = [
        ("adopted", Refusal::Absent),
        ("bare", Refusal::MissingPassword { role: bare.reader.clone() }),
        ("cased", Refusal::SchemaFile { path: "init.SQL".into() }),
        ("claimed", foreign("claimed_next", vec![])),
        ("distant", Refusal::ForeignOwner { role: "supplier".to_owned() }),
        ("foreign", foreign("foreign", vec![])),
        ("gaining", Refusal::SchemaManagement),
        ("gone", Refusal::Absent),
        ("long", Refusal::LongName { name: long.owner.clone() }),
        ("losing", Refusal::SchemaManagement),
        ("moved", foreign("mover", vec![])),
        ("nested", Refusal::SchemaFile { path: "archive/init.sql".into() }),
        ("read", Refusal::Absent),
        ("twice", Refusal::Repeated),
        ("used", foreign("used", uses)),
        ("vain", Refusal::OwnPrincipal { login: "vain".to_owned() }),
    ];
    let logins = [("courier", Refusal::MissingPassword { role: "courier".to_owned() }), ("editing", foreign(&sound.editor, vec![])), ("guest", foreign("guest", vec![]))];
    let databases = databases.map(|(name, reason)| (Subject::Database(name.to_owned()), reason));
    let expected = databases.into_iter().chain(logins.map(|(name, reason)| (Subject::Role(name.to_owned()), reason))).collect::<Vec<_>>();
    assert_eq!(refused.collect::<Result<Vec<_>, _>>()?, expected, "what is refused, and why");
    Ok(())
}

#[rstest]
#[case::the_same(|free| Some(free), false)]
#[case::unknown(|_| None, false)]
#[case::twice_as_much(|free| Some(2 * free), false)]
#[case::half_of_it(|free| Some(free / 2), true)]
fn a_limit_on_temporary_files_stays_until_half_of_the_free_disk_is_gone(#[case] free: fn(u64) -> Option<u64>, #[case] is_tightened: bool) {
    let (names, password, server) = (role_names("shop"), SecretString::from("drawn"), observed_server(100));
    let spec = request(vec![database_spec(&names)], &password);
    let planned = |observed| spec.plan(observed, NonZero::<usize>::MIN).databases.into_values().flat_map(|database| database.changes).collect::<Vec<_>>();
    let capacity = Capacity { free_bytes: server.capacity.free_bytes.and_then(free), ..server.capacity };
    let (first, fresh) = (planned(server), planned(LiveState { capacity, ..LiveState::default() }));
    let first = first.into_iter().find_map(|change| if let DatabaseChange::LimitTempFiles { kibibytes, .. } = change { kibibytes } else { None });
    let temp_file_limit = first.map_or(TempFileLimit::Unset, TempFileLimit::Kibibytes);
    let held = Database { owner: "shop".to_owned(), claim: Claim::Own, granted_writers: ["shop".to_owned()].into(), temp_file_limit, ..Database::default() };
    let second = planned(LiveState { capacity, databases: [("shop".to_owned(), held)].into(), ..LiveState::default() });
    let tightened = fresh.into_iter().filter(|change| is_tightened && matches!(change, DatabaseChange::LimitTempFiles { .. })).collect::<Vec<_>>();
    assert_eq!((first.is_some(), second), (true, tightened), "whether a new database is limited, and what changes in one with {first:?} KiB");
}

#[rstest]
#[case::due(Retirement::Due, &["old"], &["login_old"], &["login_current", "login_elsewhere"])]
#[case::deferred(Retirement::Deferred, &[], &[], &["login_elsewhere"])]
fn retiring_a_sender_takes_its_logins_once_it_is_due_and_leaves_active_and_unselected_ones(
    #[case] retirement: Retirement,
    #[case] disabled: &[&str],
    #[case] removed: &[&str],
    #[case] staying: &[&str],
) {
    let (names, password) = (role_names("shop"), SecretString::from("drawn"));
    let login = |user, principal| IssuedLogin { user, principal, password: &password, database: "shop" };
    let recorded = [("shop".to_owned(), names.clone())];
    let spec = ServerSpec {
        logins: vec![sender("current")],
        issued: vec![login("login_old", Principal::Role("old")), login("login_current", Principal::Role("current"))],
        clients: vec![Client { login: login("login_elsewhere", Principal::Viewer(&names)), reader: None, demand: Demand::default() }],
        credentials: BTreeMap::from([("current", &password)]),
        recorded: &recorded,
        recorded_logins: vec!["old", "current"],
        retirement,
        ..
    };
    let active = |name: &str| (name.to_owned(), Ok(Role { login: LoginState::Active, connection_limit: Some(1), .. }));
    let roles = ["old", "current", "other", "login_old", "login_current", "login_elsewhere"].map(active).into();
    let plan = spec.plan(LiveState { roles, ..observed_server(100) }, NonZero::<usize>::MIN);
    let (ending, serving): (Vec<_>, Vec<_>) = plan.logins.iter().partition_map(|(&user, login)| if login.changes == [RoleChange::Remove] { Either::Left(user) } else { Either::Right(user) });
    assert_eq!(plan.roles, disabled.iter().map(|&role| (role, vec![RoleChange::Disable])).collect::<BTreeMap<_, _>>(), "changes of roles");
    assert_eq!((ending.as_slice(), serving.as_slice()), (removed, staying), "logins that go, and those that are settled, also of another backend");
    assert_eq!(plan.defers, disabled.is_empty(), "whether something is left for later");
}
