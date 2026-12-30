use core::{assert_matches, error::Error, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use nonempty_collections::nev;
use rstest::rstest;
use secrecy::SecretString;
use zirbana_docker::{Docker, Host, Namespace};
use zirbana_postgres::databases::{Acquisition, Claim, Creation, Database, DatabaseChanges, DatabaseRefusal, Grant, LiveState, LoginChange, Refusal, Retirement, SchemaState, Subject, TempFileLimit};
use zirbana_postgres::docker::Evaluation;
use zirbana_postgres::installation::{MAX_IDENTIFIER_LENGTH, RoleNames};
use zirbana_postgres::roles::connection_limits::Capacity;
use zirbana_postgres::roles::{Client, Excess, IssuedLogin, LoginSpec, LoginState, ManagedRole, Role, RoleChange, RoleUse};
use zirbana_postgres::schema::{Declaration, Desired};
use zirbana_postgres::{DatabaseSpec, Demand, PostgresError, ServerPlan, ServerSpec};

use super::fixtures::{credentials, database_spec, observed_server, role_names, server_spec, sql_files};

// --- [FIXTURES] ------------------------------------------------------------------------

fn refusals(refused: BTreeMap<Subject, PostgresError>) -> Vec<(Subject, Vec<Refusal>)> {
    fn reasons(failure: PostgresError) -> Vec<Refusal> {
        match failure {
            PostgresError::Database(DatabaseRefusal { reason, .. }) => vec![reason],
            PostgresError::Independent(failures) => failures.into_iter().flat_map(reasons).collect(),
            _ => Vec::new(),
        }
    }
    refused.into_iter().filter(|(subject, _)| matches!(subject, Subject::Database(_))).map(|(subject, failure)| (subject, reasons(failure))).collect()
}

const fn active(connection_limit: i32) -> Role { Role::Managed(ManagedRole { login: LoginState::Active, connection_limit: Some(connection_limit), .. }) }

fn gifted(login: ManagedRole, is_revocable: bool) -> ManagedRole {
    ManagedRole { excess: vec![Excess::Membership { role: "ledger".to_owned(), grantor: "supplier".to_owned(), is_revocable }], ..login }
}

const fn kind(change: &LoginChange<'_>) -> &'static str {
    match change {
        LoginChange::GrantGroup(_) => "group",
        LoginChange::GrantPrincipal => "principal",
        LoginChange::CopySettings => "settings",
        LoginChange::Role(RoleChange::Create(_)) => "create",
        LoginChange::Role(RoleChange::ResetLogin(_)) => "reset",
        LoginChange::Role(RoleChange::LimitConnections(_)) => "limit",
        LoginChange::Role(RoleChange::Revoke(_)) => "revoke",
        LoginChange::Role(RoleChange::Disable | RoleChange::LeaveDatabase(_)) => "end",
    }
}

fn applied(plan: &ServerPlan<'_, Declaration<'_>>) -> LiveState {
    let roles = plan
        .roles
        .iter()
        .flat_map(|(role, changes)| changes.iter().filter_map(move |change| if let RoleChange::LimitConnections(limit) = change { Some(((*role).to_owned(), active(*limit))) } else { None }));
    let databases = plan.databases.iter().filter_map(|(name, database)| {
        let Some(Creation::New { owner }) = &database.creation else { return None };
        let temp_file_limit = database.changes.temp_file_limit.as_ref()?.kibibytes.map_or(TempFileLimit::Unset, TempFileLimit::Kibibytes);
        let granted_writers = BTreeSet::from([(*name).to_owned()]);
        Some(((*name).to_owned(), Database { owner: (*owner).to_owned(), claim: Claim::Own, granted_writers, temp_file_limit, ..Database::default() }))
    });
    LiveState { capacity: plan.observed.capacity, roles: roles.collect(), databases: databases.collect(), ..LiveState::default() }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REFUSALS]

#[test]
fn a_schema_that_would_be_read_in_part_or_taken_over_is_refused() -> Result<(), Box<dyn Error>> {
    let (docker, namespace) = (Docker::connect(Host::socket(Path::new("/nowhere/docker.sock")))?, Namespace::new("tests"));
    let image = format!("registry.invalid/postgres@sha256:{}", "0".repeat(64)).parse()?;
    let evaluation = Evaluation { docker: &docker, namespace: &namespace, image: &image };
    let [gaining, losing, nested, cased, kept, gone, lost] = ["gaining", "losing", "nested", "cased", "kept", "gone", "lost"].map(role_names);
    let [usual, below, upper] = ["init.sql", "archive/init.sql", "init.SQL"].map(|path| sql_files(&[(path, "select 1;")]));
    let declaring = |names, files| {
        let declaration = Declaration { files, allowed_hazards: const { &BTreeSet::new() }, .. };
        DatabaseSpec { schema: Some(Desired::Declared { declaration, evaluation }), ..database_spec(names) }
    };
    let filled = |names, schema| DatabaseSpec { schema: Some(schema), ..database_spec(names) };
    let [kept, gone, lost] = [filled(&kept, Desired::Unchanged), filled(&gone, Desired::Unchanged), filled(&lost, Desired::Restored)];
    let wanted = [declaring(&gaining, &usual), database_spec(&losing), declaring(&nested, &below), declaring(&cased, &upper), kept, gone, lost];
    let applied = SchemaState::Applied(["earlier".to_owned()].into());
    let current = [("gaining", SchemaState::Unmanaged), ("losing", applied.clone()), ("kept", applied)];
    let databases = current.map(|(name, schema)| (name.to_owned(), Database { owner: name.to_owned(), schema, ..Database::default() })).into();
    let password = SecretString::from("drawn");
    let spec = ServerSpec { credentials: &credentials(&wanted, &password), ..server_spec(&wanted) };
    let plan = spec.plan(LiveState { databases, ..observed_server(100) }, NonZero::<usize>::MIN);
    let expected = [
        ("cased", Refusal::SchemaFile { path: "init.SQL".into() }),
        ("gaining", Refusal::SchemaManagement),
        ("gone", Refusal::Absent),
        ("losing", Refusal::SchemaManagement),
        ("nested", Refusal::SchemaFile { path: "archive/init.sql".into() }),
    ];
    assert_eq!(plan.databases.into_keys().collect::<Vec<_>>(), ["kept", "lost"], "databases the plan goes on with, one of which an archive fills");
    assert_eq!(refusals(plan.refused), expected.map(|(database, refusal)| (Subject::Database(database.to_owned()), vec![refusal])));
    Ok(())
}

#[test]
fn a_plan_names_what_each_database_lacks_and_changes_none_of_its_roles() {
    let [sound, bare, foreign, twice] = ["sound", "bare", "foreign", "twice"].map(role_names);
    let long = RoleNames { owner: "o".repeat(MAX_IDENTIFIER_LENGTH + 1), ..role_names("long") };
    let wanted = [&sound, &bare, &foreign, &long, &twice, &twice].map(database_spec);
    let password = SecretString::from("drawn");
    let mut credentials = credentials(&wanted, &password);
    credentials.remove(&bare.reader);
    let logins = [LoginSpec { role: "courier", direct_connections: 1, pooled_clients: BTreeMap::new(), .. }];
    let spec = ServerSpec { logins: &logins, credentials: &credentials, ..server_spec(&wanted) };
    let plan = spec.plan(LiveState { roles: [(foreign.writer.clone(), Role::Unmanaged)].into(), ..observed_server(100) }, NonZero::<usize>::MIN);
    assert_eq!((plan.created().collect::<Vec<_>>(), plan.roles.into_keys().collect::<Vec<_>>()), (vec!["sound"], vec!["sound", "sound_read"]), "what the plan still makes");
    assert_matches!(plan.refused.get(&Subject::Role("courier".to_owned())), Some(PostgresError::Refused { .. }), "a login without a password that uses no database");
    let expected = [
        ("bare", Refusal::MissingPassword { role: bare.reader.clone() }),
        ("foreign", Refusal::ForeignRole { role: foreign.writer.clone() }),
        ("long", Refusal::LongName { name: long.owner.clone() }),
        ("twice", Refusal::Repeated),
    ];
    assert_eq!(refusals(plan.refused), expected.map(|(database, refusal)| (Subject::Database(database.to_owned()), vec![refusal])));
}

// --- [CHANGES]

#[rstest]
#[case::the_same(|free| Some(free), false)]
#[case::unknown(|_| None, false)]
#[case::twice_as_much(|free| Some(2 * free), false)]
#[case::half_of_it(|free| Some(free / 2), true)]
fn an_applied_plan_leaves_nothing_until_less_disk_is_free(#[case] free: fn(u64) -> Option<u64>, #[case] is_tightened: bool) {
    let names = ["shop", "blog"].map(role_names);
    let wanted = names.each_ref().map(database_spec);
    let password = SecretString::from("drawn");
    let spec = ServerSpec { credentials: &credentials(&wanted, &password), ..server_spec(&wanted) };
    let first = spec.plan(observed_server(100), NonZero::<usize>::MIN);
    let LiveState { capacity, .. } = first.observed;
    let observed = LiveState { capacity: Capacity { free_bytes: capacity.free_bytes.and_then(free), ..capacity }, ..applied(&first) };
    let second = spec.plan(observed, NonZero::<usize>::MIN);
    assert_eq!((second.is_empty(), second.roles.len()), (!is_tightened, 0), "{:?}", second.databases);
    let others = second.databases.into_values().map(|database| DatabaseChanges { temp_file_limit: None, ..database.changes });
    assert!(others.into_iter().all(|changes| changes == DatabaseChanges::default()), "less disk changes more than the limits on temporary files");
}

#[rstest]
#[case::due(Retirement::Due)]
#[case::deferred(Retirement::Deferred)]
fn retiring_a_sender_takes_its_logins_once_it_is_due_and_leaves_active_and_unselected_ones(#[case] retirement: Retirement) {
    let ([retired, serving, unrelated], password) = (["old", "current", "other"], SecretString::from("drawn"));
    let logins = [LoginSpec { role: serving, direct_connections: 1, pooled_clients: BTreeMap::new(), .. }];
    let login = |user, principal| IssuedLogin { user, principal, password: &password, database: "shop" };
    let issued = [login("login_old", retired), login("login_current", serving)];
    let recorded = [("shop".to_owned(), role_names("shop"))];
    let clients = [Client { login: login("login_elsewhere", "shop_view"), reader: None, demand: Demand::default() }];
    let credentials = BTreeMap::from([(serving.to_owned(), &password)]);
    let wanted = ServerSpec { logins: &logins, issued: &issued, clients: &clients, credentials: &credentials, recorded: &recorded, recorded_logins: &[retired, serving], retirement, .. };
    let named = |name: &str| (name.to_owned(), active(1));
    let observed = LiveState { roles: [retired, serving, unrelated].map(named).into(), issued: ["login_old", "login_current", "login_elsewhere"].map(named).into(), ..observed_server(100) };
    let plan = wanted.plan(observed, NonZero::<usize>::MIN);
    let expected = match retirement {
        Retirement::Due => (BTreeMap::from([(retired, vec![RoleChange::Disable])]), BTreeMap::from([("shop", vec!["login_old"])]), false),
        Retirement::Deferred => (BTreeMap::new(), BTreeMap::new(), true),
    };
    assert_eq!((plan.roles, plan.retired_logins, plan.defers), expected, "roles and logins that go, and whether some are left");
    let staying: &[&str] = match retirement {
        Retirement::Due => &["login_current", "login_elsewhere"],
        Retirement::Deferred => &["login_elsewhere"],
    };
    assert_eq!(plan.logins.into_keys().collect::<Vec<_>>(), staying, "logins that are settled, also of another backend");
}

// --- [LOGINS]

#[rstest]
#[case::as_its_role(Some, &[])]
#[case::absent(|_: ManagedRole| None, &["create", "limit", "principal", "settings"])]
#[case::with_another_password(|login: ManagedRole| Some(ManagedRole { login: LoginState::PasswordMismatch, ..login }), &["reset"])]
#[case::without_the_rights_of_its_role(|login: ManagedRole| Some(ManagedRole { login: LoginState::MembershipMismatch, ..login }), &["principal"])]
#[case::with_settings_of_its_own(|login: ManagedRole| Some(ManagedRole { settings_drifted: true, ..login }), &["settings"])]
#[case::with_a_right_too_many(|login: ManagedRole| Some(gifted(login, true)), &["revoke"])]
#[case::with_a_right_nobody_here_can_revoke(|login: ManagedRole| Some(gifted(login, false)), &[])]
fn a_plan_names_what_an_issued_login_lacks_and_is_empty_without_it(#[case] found: fn(ManagedRole) -> Option<ManagedRole>, #[case] expected: &[&str]) {
    let (names, password) = (role_names("shop"), SecretString::from("drawn"));
    let wanted = [database_spec(&names)];
    let issued = [IssuedLogin { user: "shop_next", principal: "shop", password: &password, database: "shop" }];
    let spec = ServerSpec { issued: &issued, credentials: &credentials(&wanted, &password), ..server_spec(&wanted) };
    let first = spec.plan(observed_server(100), NonZero::<usize>::MIN);
    let login = ManagedRole { login: LoginState::Active, connection_limit: first.limits.roles.get("shop").copied(), .. };
    let issued = found(login).map(|login| ("shop_next".to_owned(), Role::Managed(login))).into_iter().collect();
    let plan = spec.plan(LiveState { issued, ..applied(&first) }, NonZero::<usize>::MIN);
    let changes = plan.logins.get("shop_next").map(|login| login.changes.iter().map(kind).collect::<Vec<_>>());
    assert_eq!((changes.as_deref(), plan.is_empty()), (Some(expected), expected.is_empty()), "what the login lacks, and whether the plan has nothing to do");
}

#[test]
fn a_login_of_somebody_else_is_refused_with_its_database_and_one_of_a_client_alone() {
    let (names, password) = (["shop", "blog"].map(role_names), SecretString::from("drawn"));
    let wanted = names.each_ref().map(database_spec);
    let login = |user, principal, database| IssuedLogin { user, principal, password: &password, database };
    let issued = [login("shop_next", "shop", "shop")];
    let client = |user, principal| Client { login: login(user, principal, "blog"), reader: None, demand: Demand::default() };
    let clients = [client("guest", "blog_view"), client("visitor", "blog_view"), client("stray", "blog_read")];
    let spec = ServerSpec { issued: &issued, clients: &clients, credentials: &credentials(&wanted, &password), ..server_spec(&wanted) };
    let foreign = ["shop_next", "guest"].map(|user| (user.to_owned(), Role::Unmanaged)).into();
    let plan = spec.plan(LiveState { issued: foreign, ..observed_server(200) }, NonZero::<usize>::MIN);
    assert_eq!((plan.created().collect::<Vec<_>>(), plan.logins.into_keys().collect::<Vec<_>>()), (vec!["blog"], vec!["visitor"]), "what the plan goes on with");
    let named = plan.refused.keys().cloned().collect::<Vec<_>>();
    assert_eq!(named, [Subject::Database("shop".to_owned()), Subject::Role("guest".to_owned()), Subject::Role("stray".to_owned())]);
    assert_eq!(refusals(plan.refused), [(Subject::Database("shop".to_owned()), vec![Refusal::ForeignRole { role: "shop_next".to_owned() }])]);
}

// --- [ADOPTION]

#[rstest]
#[case::made_by_hand("former", Claim::Nobody, None, Some("former"))]
#[case::of_another_app("blog", Claim::Own, None, Some("blog"))]
#[case::cut_after_its_owner_changed("shop", Claim::Own, Some("former"), Some("former"))]
#[case::adopted_before("shop", Claim::Own, None, None)]
fn an_adoption_takes_over_from_former_owners_until_it_has_ended(#[case] owner: &str, #[case] claim: Claim, #[case] adopted_from: Option<&str>, #[case] former: Option<&str>) {
    let (names, password) = (role_names("shop"), SecretString::from("drawn"));
    let wanted = [DatabaseSpec { acquisition: Acquisition::Adopt, ..database_spec(&names) }];
    let spec = ServerSpec { credentials: &credentials(&wanted, &password), ..server_spec(&wanted) };
    let owners = [(owner.to_owned(), true)].into();
    let current = Database { owner: owner.to_owned(), claim, adopted_from: adopted_from.map(str::to_owned), owners, granted_writers: ["shop".to_owned()].into(), ..Database::default() };
    let plan = spec.plan(LiveState { databases: [("shop".to_owned(), current)].into(), ..observed_server(100) }, NonZero::<usize>::MIN);
    let changes = plan.databases.get("shop").map(|database| &database.changes);
    let expected = former.map(|former| Grant { roles: &names, former_owners: Some([former.to_owned()].into()) });
    assert_eq!(changes.map(|changes| (changes.owner.is_some(), changes.privileges.clone())), Some((owner != "shop", expected)));
}

#[test]
fn an_adoption_that_needs_a_role_in_use_or_an_owner_out_of_reach_is_refused() {
    let (names, password) = (["used", "distant"].map(role_names), SecretString::from("drawn"));
    let wanted = names.each_ref().map(|names| DatabaseSpec { acquisition: Acquisition::Adopt, ..database_spec(names) });
    let spec = ServerSpec { credentials: &credentials(&wanted, &password), ..server_spec(&wanted) };
    let held = |owner: &str, is_represented| Database { owner: owner.to_owned(), owners: [(owner.to_owned(), is_represented)].into(), ..Database::default() };
    let databases = [("used".to_owned(), held("former", true)), ("distant".to_owned(), held("supplier", false))].into();
    let uses = nev![RoleUse::Superuser, RoleUse::Owner("ledger".to_owned())];
    let plan = spec.plan(LiveState { databases, roles: [("used".to_owned(), Role::Shared(uses.clone()))].into(), ..observed_server(100) }, NonZero::<usize>::MIN);
    assert!(plan.databases.is_empty() && plan.roles.is_empty(), "{:?} and {:?} go on", plan.databases, plan.roles);
    let expected = [("distant", Refusal::ForeignOwner { role: "supplier".to_owned() }), ("used", Refusal::SharedRole { role: "used".to_owned(), uses })];
    assert_eq!(refusals(plan.refused), expected.map(|(database, refusal)| (Subject::Database(database.to_owned()), vec![refusal])));
}
