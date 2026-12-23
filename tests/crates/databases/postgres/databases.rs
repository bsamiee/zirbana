use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use zirbana_postgres::databases::{ChangeTarget, Database, SchemaState};
use zirbana_postgres::extensions::ExtensionChange;
use zirbana_postgres::roles::{Role, RoleState};
use zirbana_postgres::schema::Comparison;
use zirbana_postgres::schema::definition::DeclaredSchema;
use zirbana_postgres::server::LiveState;
use zirbana_postgres::{DatabaseChange, DatabaseSpec, ServerSpec};

use super::fixtures::{FREE, files, requested, roles, server, spec};

// --- [VALUES] --------------------------------------------------------------------------

const SAMPLE: [(&str, &str); 1] = [("001_init.sql", "create table note (body text);\n")];
const DIGEST: &str = "c8025ef1162aa14157a2ef843fd5fb01b94fdb618ac3c42fde3f9ad09f25b487";
const PORTFOLIO: &str = "portfolio_db";
const MIGRATOR: &str = "portfolio_db_owner";

// --- [FIXTURES] ------------------------------------------------------------------------

fn held(owner: &str, schema: SchemaState) -> Database {
    Database { owner: owner.to_owned(), schema, is_marked: true, privileges_current: true, temp_file_limits: vec![Some(1_048_576)], ..Database::default() }
}

fn runtime() -> Vec<String> { vec![PORTFOLIO.to_owned(), format!("{PORTFOLIO}_read")] }

fn limited() -> DatabaseChange { DatabaseChange::SetTempFileLimit { database: PORTFOLIO.to_owned(), roles: runtime(), kibibytes: Some(1_048_576) } }

fn grant(declared_schema: bool) -> DatabaseChange { DatabaseChange::GrantPrivileges { database: PORTFOLIO.to_owned(), roles: roles(PORTFOLIO), declared_schema } }

fn vector() -> BTreeMap<String, Option<String>> { [("vector".to_owned(), None)].into() }

fn library_paths(path: &str) -> BTreeMap<String, String> { [("extension_control_path".to_owned(), path.to_owned())].into() }

fn extensions(path: &str) -> DatabaseChange { DatabaseChange::UpdateExtensions { database: PORTFOLIO.to_owned(), extensions: vector(), library_paths: library_paths(path) } }

fn structured() -> DatabaseChange {
    DatabaseChange::ApplySchema {
        database: PORTFOLIO.to_owned(),
        roles: roles(PORTFOLIO),
        schema: Comparison::Deferred { files: files(&SAMPLE).into_iter().collect(), allowed_hazards: BTreeSet::new() },
        digest: DIGEST.to_owned(),
        lock_timeout: Duration::from_secs(3),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::fresh_with_extension(true, None, true, None, vec![
    DatabaseChange::CreateDatabase { database: PORTFOLIO.to_owned(), owner: MIGRATOR.to_owned() },
    extensions("$system"), grant(true), limited(), structured()
])]
#[case::taking_ownership_on_gaining_structure(true, Some(held(PORTFOLIO, SchemaState::Empty)), true, None, vec![
    DatabaseChange::AlterOwner { database: PORTFOLIO.to_owned(), owner: MIGRATOR.to_owned() }, extensions("$system"), grant(true), structured()
])]
#[case::recovering_pending_structure(true, Some(held(MIGRATOR, SchemaState::Pending)), false, None, vec![structured()])]
#[case::matching_receipt_still_checks_the_live_schema(true, Some(held(MIGRATOR, SchemaState::Applied(DIGEST.to_owned()))), false, None, vec![structured()])]
#[case::already_applied_adding_extension(true, Some(held(MIGRATOR, SchemaState::Applied(DIGEST.to_owned()))), true, None, vec![extensions("$system"), grant(true), structured()])]
#[case::already_applied_losing_grants(true, Some(Database { privileges_current: false, ..held(MIGRATOR, SchemaState::Applied(DIGEST.to_owned())) }), false, None, vec![grant(true), structured()])]
#[case::installing_from_the_declared_path_before_configuring_the_database(
    true, Some(Database { settings_drifted: true, ..held(MIGRATOR, SchemaState::Applied("earlier-receipt".to_owned())) }),
    true, Some(BTreeMap::from([("Extension_Control_Path".to_owned(), "/srv/extensions".to_owned()), ("jit".to_owned(), "false".to_owned())])),
    vec![
        extensions("/srv/extensions"),
        DatabaseChange::Configure { database: PORTFOLIO.to_owned(), settings: [("Extension_Control_Path".to_owned(), "/srv/extensions".to_owned()), ("jit".to_owned(), "false".to_owned())].into() },
        grant(true), structured()
    ]
)]
#[case::reapplying_the_settings_of_a_new_extension(
    true, Some(held(MIGRATOR, SchemaState::Applied(DIGEST.to_owned()))), true, Some(BTreeMap::from([("hnsw.ef_search".to_owned(), "80".to_owned())])),
    vec![
        extensions("$system"), DatabaseChange::Configure { database: PORTFOLIO.to_owned(), settings: [("hnsw.ef_search".to_owned(), "80".to_owned())].into() },
        grant(true), structured()
    ]
)]
#[case::fresh_without_structure(false, None, false, None, vec![
    DatabaseChange::CreateDatabase { database: PORTFOLIO.to_owned(), owner: PORTFOLIO.to_owned() },
    grant(false), limited()
])]
#[case::explicit_temporary_file_limit_supersedes_the_disk_budget(
    false, None, false, Some([("temp_file_limit".to_owned(), "15MB".to_owned())].into()), vec![
        DatabaseChange::CreateDatabase { database: PORTFOLIO.to_owned(), owner: PORTFOLIO.to_owned() },
        DatabaseChange::Configure { database: PORTFOLIO.to_owned(), settings: [("temp_file_limit".to_owned(), "15MB".to_owned())].into() },
        grant(false)
    ]
)]
#[case::explicit_temporary_file_limit_removes_the_earlier_budget(
    false, Some(Database { settings_drifted: true, ..held(PORTFOLIO, SchemaState::Unmanaged) }), false, Some([("temp_file_limit".to_owned(), "15MB".to_owned())].into()), vec![
        DatabaseChange::Configure { database: PORTFOLIO.to_owned(), settings: [("temp_file_limit".to_owned(), "15MB".to_owned())].into() },
        DatabaseChange::SetTempFileLimit { database: PORTFOLIO.to_owned(), roles: runtime(), kibibytes: None }
    ]
)]
#[case::empty_when_losing_structure(false, Some(held(MIGRATOR, SchemaState::Empty)), false, None, vec![
    DatabaseChange::AlterOwner { database: PORTFOLIO.to_owned(), owner: PORTFOLIO.to_owned() }, grant(false)
])]
#[case::existing_data_under_the_runtime_role(false, Some(held(PORTFOLIO, SchemaState::Unmanaged)), false, None, vec![])]
#[case::unclaimed_database_refreshes_grants(false, Some(Database { is_marked: false, ..held(PORTFOLIO, SchemaState::Unmanaged) }), false, None, vec![grant(false)])]
fn database_changes_keep_native_prerequisites_in_order(
    #[case] wants_schema: bool,
    #[case] database: Option<Database>,
    #[case] upgrade: bool,
    #[case] settings: Option<BTreeMap<String, String>>,
    #[case] expected: Vec<DatabaseChange>,
) -> Result<(), Box<dyn Error>> {
    let names = roles(PORTFOLIO);
    let schema = files(&SAMPLE);
    let requested_extensions = wants_schema.then(vector).unwrap_or_default();
    let settings = settings.unwrap_or_default();
    let wanted = DatabaseSpec {
        schema: wants_schema.then_some(DeclaredSchema { files: &schema, allowed_hazards: const { &BTreeSet::new() }, .. }),
        extensions: &requested_extensions,
        settings: &settings,
        ..requested(&names)
    };
    let proposals = upgrade.then(|| ExtensionChange { name: "vector".to_owned(), installed: None, version: "0.8.2".to_owned(), dependency: false });
    let observed = LiveState {
        library_paths: library_paths("$system"),
        extension_changes: [(PORTFOLIO.to_owned(), proposals.into_iter().collect())].into(),
        databases: database.map(|held| (PORTFOLIO.to_owned(), held)).into_iter().collect(),
        ..server(14)
    };
    let got = ServerSpec { free_bytes: Some(FREE * 2), ..spec(&[wanted]) }.plan(&observed, NonZero::<usize>::MIN).map_err(|refusals| refusals.first().clone())?;
    assert_eq!(got.changes.into_iter().filter(|step| matches!(step.target(), ChangeTarget::Database(_))).collect::<Vec<_>>(), expected, "{wanted:?} with {observed:?}");
    Ok(())
}

#[test]
fn login_reconciliation_preserves_foreign_roles_and_precedes_database_work() -> Result<(), Box<dyn Error>> {
    let [shop, portfolio, occupied, adoptable, new] = ["shop_db", PORTFOLIO, "occupied_db", "adoptable_db", "new_db"].map(roles);
    let schema = files(&SAMPLE);
    let wanted = [
        requested(&shop),
        DatabaseSpec { schema: Some(DeclaredSchema { files: &schema, allowed_hazards: const { &BTreeSet::new() }, .. }), ..requested(&portfolio) },
        requested(&occupied),
        requested(&adoptable),
        requested(&new),
    ];
    let held_roles = [
        ("shop_db", RoleState::Terminating, Some(15)),
        ("shop_db_owner", RoleState::Active, None),
        ("shop_db_read", RoleState::Disabled, Some(9)),
        (PORTFOLIO, RoleState::Active, Some(15)),
        (MIGRATOR, RoleState::PasswordMismatch, None),
        ("portfolio_db_read", RoleState::Active, None),
        ("occupied_db", RoleState::Foreign, None),
        ("occupied_db_read", RoleState::Active, None),
        ("adoptable_db", RoleState::Unmanaged, Some(15)),
        ("adoptable_db_read", RoleState::Active, None),
        ("old_db", RoleState::PasswordMismatch, None),
        ("old_db_owner", RoleState::Disabled, None),
        ("foreign_db", RoleState::Foreign, None),
    ]
    .into_iter()
    .map(|(role, state, connection_limit)| (role.to_owned(), Role { state, connection_limit }))
    .collect();
    let observed = LiveState { roles: held_roles, databases: BTreeMap::from([("old_db".to_owned(), held("old_db", SchemaState::Unmanaged))]), ..server(100) };
    let planned = spec(&wanted).plan(&observed, NonZero::<usize>::MIN).map_err(|refusals| refusals.first().clone())?;
    let first_database = planned.changes.iter().position(|step| matches!(step.target(), ChangeTarget::Database(_))).ok_or("missing database work")?;
    let (role_steps, database_steps) = planned.changes.split_at(first_database);
    let changes = role_steps.iter().filter(|step| !matches!(step, DatabaseChange::LimitConnections { .. })).cloned().collect::<Vec<_>>();
    let expected = [
        DatabaseChange::CreateRole { role: "new_db".to_owned() },
        DatabaseChange::CreateRole { role: "new_db_read".to_owned() },
        DatabaseChange::DisableRole { role: "old_db".to_owned() },
        DatabaseChange::ResetPassword { role: MIGRATOR.to_owned() },
        DatabaseChange::EnableLogin { role: "shop_db".to_owned() },
        DatabaseChange::DisableRole { role: "shop_db_owner".to_owned() },
        DatabaseChange::EnableLogin { role: "shop_db_read".to_owned() },
    ];
    assert_eq!(changes, expected);
    let limited = role_steps
        .iter()
        .filter_map(|step| match step {
            DatabaseChange::LimitConnections { role, connections } => Some((role.as_str(), *connections)),
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        limited,
        [("adoptable_db", 15), ("adoptable_db_read", 3), ("new_db", 15), ("new_db_read", 3), ("occupied_db_read", 3), (MIGRATOR, 2), ("portfolio_db_read", 3), ("shop_db_read", 3)].into(),
        "fourteen backends and one direct maintenance session for each runtime role, with known matching limits retained"
    );
    assert!(
        database_steps.iter().all(|step| matches!(step.target(), ChangeTarget::Database(database) if database != "old_db")),
        "database work follows role repair and preserves the retired database"
    );
    Ok(())
}
