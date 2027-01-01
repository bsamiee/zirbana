use core::{error::Error, num::NonZero};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use itertools::{Either, Itertools};
use rstest::rstest;
use secrecy::SecretString;
use zirbana_docker::{Docker, Host, Namespace, Project};
use zirbana_postgres::databases::{Acquisition, Claim, Contents, Database, DatabaseChange, LiveState, Refusal, Retirement, SchemaState, Subject, TempFileLimit};
use zirbana_postgres::docker::Evaluation;
use zirbana_postgres::extensions::ExtensionChange;
use zirbana_postgres::installation::{MAX_IDENTIFIER_LENGTH, RoleNames};
use zirbana_postgres::roles::connection_limits::Capacity;
use zirbana_postgres::roles::{Client, IssuedLogin, LoginSpec, LoginState, Principal, Role, RoleChange, RoleUse};
use zirbana_postgres::schema::{Declaration, Desired};
use zirbana_postgres::{DatabaseSpec, Demand, PostgresError, ServerSpec};

// --- [VALUES] --------------------------------------------------------------------------

const FREE: u64 = 12 << 30;

// --- [FIXTURES] ------------------------------------------------------------------------

const fn declared(roles: &RoleNames) -> DatabaseSpec<'_> { DatabaseSpec { name: roles.writer.as_str(), roles, .. } }
const fn sender(role: &str) -> LoginSpec<'_> { LoginSpec { role, .. } }
const fn admitting(max_connections: u32) -> Capacity { Capacity { max_connections, reserved_connections: 3, free_bytes: Some(FREE) } }

fn request<'spec>(databases: Vec<DatabaseSpec<'spec>>, password: &'spec SecretString) -> ServerSpec<'spec> {
    let credentials = databases.iter().flat_map(|database| database.roles.iter()).map(|role| (role, password)).collect();
    ServerSpec { databases, credentials, .. }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_plan_names_what_each_database_and_login_lacks_and_goes_on_with_the_others() -> Result<(), Box<dyn Error>> {
    const SETTING: &str = "ALTER DATABASE visited SET work_mem TO '9MB'";
    let docker = Docker::connect(Host::socket(Path::new("/nowhere/docker.sock")))?.project(&Project::new(Namespace::new("tests"), "shop"), NonZero::<usize>::MIN);
    let image = format!("registry.invalid/postgres@sha256:{}", "0".repeat(64)).parse()?;
    let evaluation = Evaluation { docker: &docker, image: &image };
    let files = BTreeMap::from([(PathBuf::from("init.sql"), b"select 1;".to_vec())]);
    let [sound, kept, lost, gaining, gone] = ["sound", "kept", "lost", "gaining", "gone"].map(RoleNames::derived);
    let [adopted, used, distant, bare, twice, claimed, vain] = ["adopted", "used", "distant", "bare", "twice", "claimed", "vain"].map(RoleNames::derived);
    let (visitor, citext) = (RoleNames::single("billing"), ExtensionChange { name: "citext".to_owned(), installed: None, version: "1.8".to_owned(), is_dependency: false });
    let long = RoleNames { owner: "o".repeat(MAX_IDENTIFIER_LENGTH + 1), ..RoleNames::derived("long") };
    let filled = |roles, schema| DatabaseSpec { acquisition: Acquisition::Create(Contents { schema: Some(schema), .. }), ..declared(roles) };
    let adopting = |roles| DatabaseSpec { acquisition: Acquisition::Adopt(Contents { .. }), ..declared(roles) };
    let held = |owner: &str, schema| Database { owner: owner.to_owned(), schema, ..Database::default() };
    let owned = |owner: &str, is_represented| Database { owners: [(owner.to_owned(), is_represented)].into(), ..held(owner, SchemaState::Unmanaged) };
    let visiting = DatabaseSpec { name: "visited", acquisition: Acquisition::Contents(Contents { .. }), ..declared(&visitor) };
    let another =
        Database { claim: Claim::Another, adopted_from: Some("former".to_owned()), setting_changes: Some(SETTING.to_owned()), outdated_collation: Some("2.36".to_owned()), ..owned("ledger", false) };
    let uses = vec![RoleUse::Superuser, RoleUse::Owner("ledger".to_owned())];
    let foreign = |role: &str, uses: &[RoleUse]| Refusal::ForeignRole { role: role.to_owned(), uses: uses.to_vec() };
    let databases = [
        (declared(&sound), None, None),
        (filled(&kept, Desired::Unchanged), Some(held("kept", SchemaState::Applied(["earlier".to_owned()].into()))), None),
        (filled(&lost, Desired::Restored), None, None),
        (visiting, Some(another), None),
        (filled(&gaining, Desired::Declared(Declaration { files: &files, evaluation, .. })), Some(held("gaining", SchemaState::Unmanaged)), Some(Refusal::SchemaManagement)),
        (filled(&gone, Desired::Unchanged), None, Some(Refusal::Absent)),
        (adopting(&adopted), None, Some(Refusal::Absent)),
        (adopting(&used), Some(owned("former", true)), Some(foreign("used", &uses))),
        (adopting(&distant), Some(owned("supplier", false)), Some(Refusal::ForeignOwner { role: "supplier".to_owned() })),
        (declared(&bare), None, Some(Refusal::MissingPassword { role: bare.reader.clone() })),
        (declared(&long), None, Some(Refusal::LongName { name: long.owner.clone() })),
        (declared(&twice), None, Some(Refusal::Repeated)),
        (declared(&twice), None, Some(Refusal::Repeated)),
        (declared(&claimed), None, Some(foreign("claimed_next", &[]))),
        (declared(&vain), None, Some(Refusal::OwnPrincipal { login: "vain".to_owned() })),
    ];

    let password = SecretString::from("drawn");
    let login = |user, principal, database| IssuedLogin { user, principal, password: &password, database };
    let client = |user, principal| Client { login: login(user, principal, "sound"), reader: None, demand: Demand::default() };
    let recorded = [("moved".to_owned(), RoleNames::derived("moved"))];
    let mut spec = ServerSpec {
        logins: vec![sender("courier"), LoginSpec { databases: ["moved"].into(), ..sender("mover") }],
        issued: vec![login("claimed_next", Principal::Role("claimed"), "claimed"), login("vain", Principal::Role("vain"), "vain")],
        clients: vec![client("guest", Principal::Viewer(&sound)), client("visitor", Principal::Viewer(&sound)), client("editing", Principal::Editor(&sound))],
        recorded: &recorded,
        ..request(databases.iter().map(|(database, ..)| *database).collect(), &password)
    };
    spec.credentials.remove(bare.reader.as_str());
    spec.credentials.insert("mover", &password);
    let taken: [(&str, &[RoleUse]); 5] = [("claimed_next", &[]), ("guest", &[]), ("mover", &[]), (&sound.editor, &[]), ("used", &uses)];
    let observed = LiveState {
        capacity: admitting(1_000),
        databases: databases.iter().filter_map(|(database, held, _)| Some((database.name.to_owned(), held.clone()?))).collect(),
        extension_changes: [("visited".to_owned(), vec![citext])].into(),
        roles: taken.map(|(role, uses)| (role.to_owned(), Err(foreign(role, uses)))).into(),
        ..LiveState::default()
    };
    let plan = spec.plan(observed, NonZero::<usize>::MIN);

    assert_eq!(
        (plan.databases.keys().copied().collect_vec(), plan.created().collect_vec()),
        (vec!["kept", "lost", "sound", "visited"], vec!["lost", "sound"]),
        "databases that go on, one of which an archive fills"
    );
    let contents = plan.databases.get("visited").map(|database| (database.changes.len(), database.preparation.iter().map(String::as_str).collect_vec()));
    let extending = r#"CREATE EXTENSION IF NOT EXISTS "citext" VERSION '1.8'"#;
    assert_eq!(contents, Some((0, vec![extending, SETTING])), "changes of the administrator where only the contents are ours, and statements before the first step of a schema");
    let (logins, roles): (Vec<_>, Vec<_>) = plan.roles.iter().partition_map(|(&name, role)| if role.login.is_some() { Either::Left(name) } else { Either::Right(name) });
    let owners = roles.into_iter().filter_map(|role| role.split('_').next()).dedup().collect_vec();
    assert_eq!((owners, logins), (vec!["kept", "lost", "sound"], vec!["visitor"]), "databases whose roles change, and logins that go on");
    let refused = plan.refused.into_values().map(|failure| if let PostgresError::Refusal { subject, reason } = failure { Ok((subject, reason)) } else { Err(failure) });
    let expected = databases.into_iter().filter_map(|(database, _, refusal)| Some((Subject::Database(database.name.to_owned()), refusal?)));
    let logins = [("courier", Refusal::MissingPassword { role: "courier".to_owned() }), ("editing", foreign(&sound.editor, &[])), ("guest", foreign("guest", &[]))];
    let expected = expected.chain([(Subject::Database("moved".to_owned()), foreign("mover", &[]))]).chain(logins.map(|(name, reason)| (Subject::Role(name.to_owned()), reason)));
    assert_eq!(refused.collect::<Result<BTreeMap<_, _>, _>>()?, expected.collect(), "what is refused, and why");
    Ok(())
}

#[test]
fn a_server_without_a_connection_for_the_pool_of_an_app_gets_no_database_for_it() {
    let (names, password) = (RoleNames::derived("shop"), SecretString::from("drawn"));
    let spec = request(vec![DatabaseSpec { demand: Demand { replicas: 1, poolers: 1, .. }, ..declared(&names) }], &password);
    let plan = spec.plan(LiveState { capacity: admitting(4), ..LiveState::default() }, NonZero::<usize>::MIN);
    let refused = plan.refused.into_values().map(|failure| if let PostgresError::Refusal { subject, reason } = failure { Ok((subject, reason)) } else { Err(failure.to_string()) });
    let expected = (Subject::Database("shop".to_owned()), Refusal::Connections { available: 0 });
    assert_eq!((refused.collect_vec(), plan.databases.len(), plan.roles.len()), (vec![Ok(expected)], 0, 0), "what is refused, and what changes");
}

#[rstest]
#[case::unknown(|_| None, false)]
#[case::twice_as_much(|free| Some(2 * free), false)]
#[case::half_of_it(|free| Some(free / 2), true)]
fn a_limit_on_temporary_files_stays_until_half_of_the_free_disk_is_gone(#[case] free: fn(u64) -> Option<u64>, #[case] is_tightened: bool) {
    let (names, password) = (RoleNames::derived("shop"), SecretString::from("drawn"));
    let spec = request(vec![declared(&names)], &password);
    let limited = |free_bytes, databases| {
        let plan = spec.plan(LiveState { capacity: Capacity { free_bytes, ..admitting(100) }, databases, ..LiveState::default() }, NonZero::<usize>::MIN);
        plan.databases.into_values().flat_map(|database| database.changes).find_map(|change| if let DatabaseChange::LimitTempFiles { kibibytes, .. } = change { kibibytes } else { None })
    };
    let first = limited(Some(FREE), BTreeMap::new());
    let temp_file_limit = first.map_or(TempFileLimit::Unset, TempFileLimit::Kibibytes);
    let held = Database { owner: "shop".to_owned(), claim: Claim::Own, granted_writers: ["shop".to_owned()].into(), temp_file_limit, ..Database::default() };
    let second = limited(free(FREE), [("shop".to_owned(), held)].into());
    assert_eq!((first.is_some(), second), (true, first.filter(|_| is_tightened).map(|kibibytes| kibibytes / 2)), "whether a new database is limited, and what changes in one with {first:?} KiB");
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
    let (names, password) = (RoleNames::derived("shop"), SecretString::from("drawn"));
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
    let plan = spec.plan(LiveState { capacity: admitting(100), roles, ..LiveState::default() }, NonZero::<usize>::MIN);
    let (logins, roles): (Vec<_>, Vec<_>) = plan.roles.iter().map(|(&name, role)| (name, role.changes.as_slice(), role.login)).partition(|(.., login)| login.is_some());
    let (ending, serving): (Vec<_>, Vec<_>) = logins.into_iter().partition_map(|(user, changes, _)| if changes == [RoleChange::Remove] { Either::Left(user) } else { Either::Right(user) });
    assert_eq!(roles.into_iter().map(|(role, changes, _)| (role, changes)).collect_vec(), disabled.iter().map(|&role| (role, &[RoleChange::Disable][..])).collect_vec(), "changes of roles");
    assert_eq!((ending.as_slice(), serving.as_slice()), (removed, staying), "logins that go, and those that are settled, also of another backend");
    assert_eq!(plan.defers, disabled.is_empty(), "whether something is left for later");
}
