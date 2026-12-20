use core::assert_matches;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::path::PathBuf;

use rstest::rstest;
use serde_json::json;
use zirbana_document::catalog::postgres::{Extension, Setting};
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::identity::Owner;
use zirbana_shares::error::SharesError;
use zirbana_shares::postgres::configuration::Changes;
use zirbana_shares::postgres::extensions::ExtensionChange;
use zirbana_shares::postgres::structure::{Declaration, Structure, read};
use zirbana_shares::postgres::{Capacity, Change, Database, DatabaseStructure, Desired, Login, Observed, Role, Server, Target, plan};

pub(super) const FREE: u64 = 12 * 1024_u64.pow(3) + 1;
pub(super) const CAPACITY: Capacity = Capacity { max_connections: 11, superuser_reserved_connections: 2, reserved_connections: 1, nofile: 1_000 };

const SAMPLE: [(&str, &str); 1] = [("001_init.sql", "create table note (body text);\n")];
const DIGEST: &str = "c8025ef1162aa14157a2ef843fd5fb01b94fdb618ac3c42fde3f9ad09f25b487";
const PORTFOLIO: &str = "portfolio_db";
const MIGRATOR: &str = "portfolio_db_owner";

pub(super) fn owner(app: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: format!("app:{app}").parse()?, key: "db".parse()? }) }

pub(super) fn requested<'request>(owner: &'request Owner, spelling: &'request str) -> Desired<'request> {
    Desired { owner, spelling, extensions: const { &BTreeSet::new() }, settings: const { &BTreeMap::new() }, folder: None, replicas: 1, work: &[], sender_replicas: const { &BTreeMap::new() } }
}

pub(super) fn server(capacity: Capacity) -> Server { Server { free: FREE, capacity, extension_changes: BTreeMap::new(), shares: BTreeMap::new() } }

fn files(entries: &[(&str, &str)]) -> BTreeMap<PathBuf, Vec<u8>> { entries.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect() }

// --- [STRUCTURE] -----------------------------------------------------------------------

#[rstest]
#[case::sql_files_in_byte_order(
    &[
        ("a.sql", "select 'a';\n"), ("README.md", "# notes\n"), ("9_early.sql", "select 9;\n"),
        ("mysql", "ignored\n"), ("B.sql", "select 'B';\n"), ("10_late.sql", "select 10;\n"),
        ("schema.sql.bak", "ignored\n"),
    ],
    &[("10_late.sql", "select 10;\n"), ("9_early.sql", "select 9;\n"), ("B.sql", "select 'B';\n"), ("a.sql", "select 'a';\n")],
    "951b5467026b3e7a8dcdf8be83b06b47e32fe737d58a5f253bf12844ff1d9863"
)]
#[case::no_sql_file(&[("README.md", "# notes\n")], &[], "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")]
#[tokio::test]
async fn a_schema_directory_supplies_only_sql_to_the_database_and_keeps_its_receipt(
    #[case] entries: &[(&str, &str)],
    #[case] applied: &[(&str, &str)],
    #[case] digest: &str,
) -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    entries.iter().try_for_each(|(path, text)| std::fs::write(directory.path().join(path), text))?;
    let schema = read(directory.path()).await?;
    let allow = ["drop-column".to_owned()];
    let owner = owner("portfolio")?;
    let desired = Desired { folder: Some(Declaration { files: &schema, allow: &allow }), ..requested(&owner, PORTFOLIO) };
    let observed = server(Capacity { max_connections: 14, ..CAPACITY });
    let expected = Change::Apply {
        database: PORTFOLIO.to_owned(),
        structure: Structure::Declared { files: applied.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect(), allow: allow.to_vec() },
        hash: digest.to_owned(),
    };
    let got = plan(&[desired], &observed, None, NonZero::<usize>::MIN).map_err(SharesError::Refused)?;
    assert_eq!(got.steps.last(), Some(&expected), "{entries:?}");
    Ok(())
}

#[tokio::test]
async fn structure_refusals_preserve_each_owners_cause_and_relative_path() -> Result<(), Box<dyn Error>> {
    let [legacy, leaving, nested, cased, both, ready] = ["legacy", "leaving", "nested", "extension-case", "both", "ready"].map(owner);
    let (legacy, leaving, nested, cased, both, ready) = (legacy?, leaving?, nested?, cased?, both?, ready?);
    let directory = tempfile::tempdir()?;
    let nested_path = directory.path().join("nested/archive/2026");
    let cased_path = directory.path().join("cased");
    let mixed_path = directory.path().join("both/hidden");
    [&nested_path, &cased_path, &mixed_path].into_iter().try_for_each(std::fs::create_dir_all)?;
    [(nested_path.join("schema.sql"), "select 1;"), (cased_path.join("indexes.SQL"), "select 2;"), (mixed_path.join("relations.sQl"), "select 3;")]
        .into_iter()
        .try_for_each(|(path, sql)| std::fs::write(path, sql))?;
    let [legacy_files, nested_files, upper_files, mixed_files] = [files(&SAMPLE), read(&directory.path().join("nested")).await?, read(&cased_path).await?, read(&directory.path().join("both")).await?];
    let structured = |owner, spelling, schema| Desired { folder: Some(Declaration { files: schema, allow: &[] }), ..requested(owner, spelling) };
    let wanted = [
        structured(&legacy, "legacy_db", &legacy_files),
        requested(&leaving, "leaving_db"),
        structured(&nested, "nested_db", &nested_files),
        structured(&cased, "extension_case_db", &upper_files),
        structured(&both, "both_db", &mixed_files),
        requested(&ready, "ready_db"),
    ];
    let observed_database = |name: &str, structure| (name.to_owned(), Observed { database: Some(Database { owner: name.to_owned(), structure, ..Database::default() }), ..Observed::default() });
    let observed = Server {
        shares: BTreeMap::from([observed_database("legacy_db", DatabaseStructure::Existing), observed_database("leaving_db", DatabaseStructure::Applied(DIGEST.to_owned()))]),
        ..server(Capacity { max_connections: 100, ..CAPACITY })
    };
    let refused = |owner, field, cause| Refusal::Unhonored { subject: Subject::Owner(owner).into(), field, by: cause, within: Subject::Local.into() };
    let got = plan(&wanted, &observed, None, NonZero::<usize>::MIN);
    let expected = [
        refused(legacy, Field::Structure, By::Changed),
        refused(leaving, Field::Structure, By::Changed),
        refused(nested, Field::StructureFile("archive/2026/schema.sql".into()), By::Nested),
        refused(cased, Field::StructureFile("indexes.SQL".into()), By::Cased),
        refused(both, Field::StructureFile("hidden/relations.sQl".into()), By::Cased),
    ];
    assert_matches!(got, Err(errors) if errors.iter().eq(&expected));
    Ok(())
}

// --- [DATABASES] -----------------------------------------------------------------------

fn held(owner: &str, structure: DatabaseStructure) -> Database { Database { owner: owner.to_owned(), structure, claimed: true, granted: true, temp: Some(1_048_576), ..Database::default() } }

fn grant(structured: bool) -> Change { Change::Grant { database: PORTFOLIO.to_owned(), structured } }

fn extensions() -> Change { Change::Extensions { database: PORTFOLIO.to_owned(), extensions: [Extension::from("vector")].into() } }

fn structured() -> Change {
    Change::Apply { database: PORTFOLIO.to_owned(), structure: Structure::Declared { files: files(&SAMPLE).into_iter().collect(), allow: Vec::new() }, hash: DIGEST.to_owned() }
}

#[rstest]
#[case::fresh_with_extension(true, None, true, false, vec![
    Change::CreateDatabase { name: PORTFOLIO.to_owned(), owner: MIGRATOR.to_owned() },
    extensions(), grant(true), Change::Bound { database: PORTFOLIO.to_owned(), temp: 1_048_576 }, structured()
])]
#[case::fresh_inheriting_extension(true, None, false, false, vec![
    Change::CreateDatabase { name: PORTFOLIO.to_owned(), owner: MIGRATOR.to_owned() },
    grant(true), Change::Bound { database: PORTFOLIO.to_owned(), temp: 1_048_576 }, structured()
])]
#[case::taking_ownership_on_gaining_structure(true, Some(held(PORTFOLIO, DatabaseStructure::Empty)), true, false, vec![
    Change::Own { database: PORTFOLIO.to_owned(), owner: MIGRATOR.to_owned() }, extensions(), grant(true), structured()
])]
#[case::recovering_pending_structure(true, Some(held(MIGRATOR, DatabaseStructure::Pending)), false, false, vec![structured()])]
#[case::matching_receipt_still_checks_the_live_schema(true, Some(held(MIGRATOR, DatabaseStructure::Applied(DIGEST.to_owned()))), false, false, vec![structured()])]
#[case::already_applied_adding_extension(true, Some(held(MIGRATOR, DatabaseStructure::Applied(DIGEST.to_owned()))), true, false, vec![extensions(), grant(true), structured()])]
#[case::already_applied_losing_grants(true, Some(Database { granted: false, ..held(MIGRATOR, DatabaseStructure::Applied(DIGEST.to_owned())) }), false, false, vec![grant(true), structured()])]
#[case::settings_drift_precedes_extension_and_schema(
    true, Some(Database { settings_drift: true, ..held(MIGRATOR, DatabaseStructure::Applied("earlier-receipt".to_owned())) }), false, true,
    vec![
        Change::Configure { database: PORTFOLIO.to_owned(), settings: [("jit".to_owned(), Setting::Boolean(false))].into() },
        extensions(), grant(true), structured()
    ]
)]
#[case::fresh_without_structure(false, None, false, false, vec![
    Change::CreateDatabase { name: PORTFOLIO.to_owned(), owner: PORTFOLIO.to_owned() },
    grant(false), Change::Bound { database: PORTFOLIO.to_owned(), temp: 1_048_576 }
])]
#[case::empty_when_losing_structure(false, Some(held(MIGRATOR, DatabaseStructure::Empty)), false, false, vec![
    Change::Own { database: PORTFOLIO.to_owned(), owner: PORTFOLIO.to_owned() }, grant(false)
])]
#[case::existing_data_under_the_runtime_role(false, Some(held(PORTFOLIO, DatabaseStructure::Existing)), false, false, vec![])]
#[case::unclaimed_database_refreshes_grants(false, Some(Database { claimed: false, ..held(PORTFOLIO, DatabaseStructure::Existing) }), false, false, vec![grant(false)])]
fn database_changes_keep_native_prerequisites_in_order(
    #[case] wants_schema: bool,
    #[case] database: Option<Database>,
    #[case] upgrade: bool,
    #[case] wants_settings: bool,
    #[case] expected: Vec<Change>,
) -> Result<(), Box<dyn Error>> {
    let owner = owner("portfolio")?;
    let schema = files(&SAMPLE);
    let requested_extensions = wants_schema.then(|| Extension::from("vector")).into_iter().collect();
    let settings = wants_settings.then(|| ("jit".to_owned(), Setting::Boolean(false))).into_iter().collect();
    let wanted = Desired { folder: wants_schema.then_some(Declaration { files: &schema, allow: &[] }), extensions: &requested_extensions, settings: &settings, ..requested(&owner, PORTFOLIO) };
    let proposals = upgrade.then(|| ExtensionChange { name: "vector".to_owned(), installed: None, version: "0.8.2".to_owned(), dependency: false });
    let observed = Server {
        free: FREE * 2,
        extension_changes: [(PORTFOLIO.to_owned(), proposals.into_iter().collect())].into(),
        shares: [(PORTFOLIO.to_owned(), Observed { database, ..Observed::default() })].into(),
        ..server(Capacity { max_connections: 14, ..CAPACITY })
    };
    let got = plan(&[wanted], &observed, None, NonZero::<usize>::MIN).map_err(SharesError::Refused)?;
    assert_eq!(got.steps.into_iter().filter(|step| matches!(step.target(), Target::Database(_))).collect::<Vec<_>>(), expected, "{observed:?}");
    Ok(())
}

// --- [ROLES] ---------------------------------------------------------------------------

#[test]
fn login_reconciliation_preserves_foreign_roles_and_precedes_database_work() -> Result<(), Box<dyn Error>> {
    let [shop, portfolio, occupied, adoptable, new] = ["shop", "portfolio", "occupied", "adoptable", "new"].map(owner);
    let (shop, portfolio, occupied, adoptable, new) = (shop?, portfolio?, occupied?, adoptable?, new?);
    let schema = files(&SAMPLE);
    let wanted = [
        requested(&shop, "shop_db"),
        Desired { folder: Some(Declaration { files: &schema, allow: &[] }), ..requested(&portfolio, PORTFOLIO) },
        requested(&occupied, "occupied_db"),
        requested(&adoptable, "adoptable_db"),
        requested(&new, "new_db"),
    ];
    let observed = Server {
        shares: [(
            "account",
            &[
                ("shop_db", Login::Draining),
                ("shop_db_owner", Login::Passed),
                ("shop_db_read", Login::Passed),
                (PORTFOLIO, Login::Passed),
                (MIGRATOR, Login::Refused),
                ("portfolio_db_read", Login::Passed),
                ("occupied_db", Login::Occupied),
                ("occupied_db_read", Login::Passed),
                ("adoptable_db", Login::Adoptable),
                ("adoptable_db_read", Login::Passed),
                ("old_db", Login::Refused),
                ("old_db_owner", Login::Retired),
                ("foreign_db", Login::Occupied),
            ][..],
        )]
        .into_iter()
        .map(|(name, roles)| {
            let roles = roles.iter().map(|&(role, login)| (role.to_owned(), Role { login, connections: None })).collect();
            (name.to_owned(), Observed { roles, database: None })
        })
        .collect(),
        ..server(Capacity { max_connections: 100, ..CAPACITY })
    };
    let planned = plan(&wanted, &observed, None, NonZero::<usize>::MIN).map_err(SharesError::Refused)?;
    let database = planned.steps.iter().position(|step| matches!(step.target(), Target::Database(_))).expect("new databases have planned work");
    let (role_steps, database_steps) = planned.steps.split_at(database);
    let changes = role_steps.iter().filter(|step| !matches!(step, Change::Limit { .. })).cloned().collect::<Vec<_>>();
    let expected = [
        Change::CreateRole { role: "new_db".to_owned() },
        Change::CreateRole { role: "new_db_read".to_owned() },
        Change::Retire { role: "old_db".to_owned() },
        Change::ResetPassword { role: MIGRATOR.to_owned() },
        Change::EnableLogin { role: "shop_db".to_owned() },
        Change::Retire { role: "shop_db_owner".to_owned() },
    ];
    assert_eq!(changes, expected);
    let limited = role_steps
        .iter()
        .filter_map(|step| match step {
            Change::Limit { role, .. } => Some(role.as_str()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        limited,
        ["adoptable_db", "adoptable_db_read", "new_db", "new_db_read", "occupied_db_read", PORTFOLIO, MIGRATOR, "portfolio_db_read", "shop_db", "shop_db_read",].into(),
        "adopted and owned roles receive limits"
    );
    assert!(database_steps.iter().all(|step| matches!(step.target(), Target::Database(_))), "no role step follows dependent database work");
    Ok(())
}

// --- [SERVER CONFIGURATION] -------------------------------------------------------------

#[test]
fn a_server_configuration_plan_distinguishes_restart_reload_and_overrides() -> Result<(), Box<dyn Error>> {
    let server = "primary";
    let desired = [("max_connections".to_owned(), "220".to_owned()), ("log_min_duration_statement".to_owned(), "250ms".to_owned()), ("log_connections".to_owned(), "off".to_owned())].into();
    let mut catalog = json!({
        "system": 7519405218081764213_u64,
        "declared": {
            "max_connections": "150", "log_min_duration_statement": "500ms",
            "log_connections": "off", "log_lock_waits": "on"
        },
        "contexts": {
            "max_connections": "postmaster", "log_min_duration_statement": "superuser",
            "log_connections": "superuser-backend", "log_lock_waits": "superuser",
            "shared_buffers": "postmaster"
        },
        "overrides": ["track_activities"],
        "pending": ["shared_buffers"],
        "loaded": false
    });
    let identity = 7519405218081764213;
    let Changes { reload, restart, loaded } = Changes::plan(&serde_json::to_vec(&catalog)?, server, &desired, Some(identity))?;
    assert_eq!((reload, restart, loaded), (["log_lock_waits", "log_min_duration_statement"].map(str::to_owned).into(), ["max_connections", "shared_buffers"].map(str::to_owned).into(), false,));
    catalog["overrides"] = json!(["max_connections", "track_activities", "zirbana.revision"]);
    let answer = serde_json::to_vec(&catalog)?;
    assert_matches!(
        Changes::plan(&answer, server, &desired, Some(identity)),
        Err(SharesError::ServerConfiguration { server: subject, reason })
            if subject == server && reason == "postgresql.auto.conf overrides max_connections, zirbana.revision"
    );
    assert_matches!(
        Changes::plan(&answer, server, &desired, Some(identity + 1)),
        Err(SharesError::ServerConfiguration { server: subject, reason })
            if subject == server && reason == format!("cluster {identity} differs from recorded cluster {}", identity + 1)
    );
    Ok(())
}
