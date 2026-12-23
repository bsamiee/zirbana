use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use rstest::rstest;
use serde_json::json;
use zirbana::catalog::postgres::{Extension, SchemaRisk, Setting};
use zirbana::errors::{By, Field, Refusal, Subject};
use zirbana::identity::{Id, Kind, Owner};
use zirbana_shares::errors::ShareFailure;
use zirbana_shares::postgres::configuration::{Changes, ServerSettings};
use zirbana_shares::postgres::extensions::ExtensionChange;
use zirbana_shares::postgres::structure::{Catalog, Declaration, SchemaHazard, SchemaPlan, Structure, read};
use zirbana_shares::postgres::{Capacity, Change, Database, DatabaseStructure, Desired, Login, Observed, Role, Server, Target, plan};

pub(super) const FREE: u64 = 12 * 1024_u64.pow(3) + 1;
pub(super) const CAPACITY: Capacity = Capacity { max_connections: 11, superuser_reserved_connections: 2, reserved_connections: 1, nofile: 1_000 };

const SAMPLE: [(&str, &str); 1] = [("001_init.sql", "create table note (body text);\n")];
const DIGEST: &str = "c8025ef1162aa14157a2ef843fd5fb01b94fdb618ac3c42fde3f9ad09f25b487";
const PORTFOLIO: &str = "portfolio_db";
const MIGRATOR: &str = "portfolio_db_owner";

pub(super) fn owner(app: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id::parse_name(app)?, key: "db".parse()? }) }

pub(super) fn requested<'request>(owner: &'request Owner, spelling: &'request str) -> Desired<'request> {
    Desired {
        owner,
        spelling,
        extensions: const { &BTreeSet::new() },
        settings: const { &BTreeMap::new() },
        folder: None,
        replicas: 1,
        work: &[],
        transfers: 0,
        sender_replicas: const { &BTreeMap::new() },
    }
}

pub(super) fn server(capacity: Capacity) -> Server { Server { free: Some(FREE), capacity, extension_changes: BTreeMap::new(), shares: BTreeMap::new() } }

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
    entries.iter().try_for_each(|(path, text)| fs_err::write(directory.path().join(path), text))?;
    let schema = read(directory.path()).await?;
    let allow = BTreeSet::from([SchemaRisk::DropColumn]);
    let owner = owner("portfolio")?;
    let desired = Desired { folder: Some(Declaration { files: &schema, allow: &allow }), ..requested(&owner, PORTFOLIO) };
    let observed = server(Capacity { max_connections: 14, ..CAPACITY });
    let expected = Change::Apply {
        database: PORTFOLIO.to_owned(),
        structure: Structure::Declared { files: applied.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect(), allow: allow.clone() },
        hash: digest.to_owned(),
    };
    let got = plan(&[desired], &observed, None, NonZero::<usize>::MIN, &Subject::Local).map_err(ShareFailure::Refused)?;
    assert_eq!(got.steps.last(), Some(&expected), "{entries:?}");
    Ok(())
}

#[test]
fn approval_changes_affect_the_plan_but_only_sql_changes_the_content_receipt() -> Result<(), Box<dyn Error>> {
    let sql = files(&SAMPLE);
    let declaration = |risks| Declaration { files: &sql, allow: risks };
    let empty = BTreeSet::new();
    let allowed = BTreeSet::from([SchemaRisk::DropType, SchemaRisk::DropColumn]);
    let parsed = zirbana::wire::read::<zirbana::catalog::postgres::Structure>(br#"{"folder":"sql","allow":["drop-column","drop-type","drop-column"]}"#)?;
    assert_eq!(parsed.allow, allowed);
    assert_eq!(declaration(&empty).digest(), declaration(&allowed).digest());
    assert_ne!(declaration(&empty).input_digest(), declaration(&allowed).input_digest());
    assert_eq!(declaration(&allowed).input_digest(), declaration(&parsed.allow).input_digest());
    let invalid = zirbana::wire::read::<zirbana::catalog::postgres::Structure>(br#"{"folder":"sql","allow":["drop-table","replace"]}"#);
    assert_matches!(invalid, Err(error) if error.path().to_string() == "allow[1]" && error.inner().to_string().contains("replace"));
    Ok(())
}

#[tokio::test]
async fn sql_folders_distinguish_invalid_roots_and_broken_declarations_from_unrelated_links() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let file = root.join("init.sql");
    fs_err::write(&file, "create table x(id int);")?;
    assert_matches!(read(&file).await, Err(ShareFailure::Io(source)) if source.kind() == io::ErrorKind::NotADirectory);
    fs_err::os::unix::fs::symlink("missing", root.join("notes"))?;
    assert_eq!(read(root).await?, files(&[("init.sql", "create table x(id int);")]));
    fs_err::os::unix::fs::symlink("missing", root.join("views.sql"))?;
    assert_matches!(read(root).await, Err(ShareFailure::Folder { source, .. }) if source.path() == Some(root.join("views.sql").as_path()));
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
    [&nested_path, &cased_path, &mixed_path].into_iter().try_for_each(fs_err::create_dir_all)?;
    [(nested_path.join("schema.sql"), "select 1;"), (cased_path.join("indexes.SQL"), "select 2;"), (mixed_path.join("relations.sQl"), "select 3;")]
        .into_iter()
        .try_for_each(|(path, sql)| fs_err::write(path, sql))?;
    let [legacy_files, nested_files, upper_files, mixed_files] = [files(&SAMPLE), read(&directory.path().join("nested")).await?, read(&cased_path).await?, read(&directory.path().join("both")).await?];
    let structured = |owner, spelling, schema| Desired { folder: Some(Declaration { files: schema, allow: const { &BTreeSet::new() } }), ..requested(owner, spelling) };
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
    let instance = Subject::Thing { kind: Kind::Instance, name: "analytics".parse()? };
    let refused = |owner, field, cause| Refusal::Unhonored { subject: Subject::Owner(owner).into(), field, by: cause, within: instance.clone().into() };
    let got = plan(&wanted, &observed, None, NonZero::<usize>::MIN, &instance);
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

#[test]
fn the_catalog_releases_consumers_before_drops_and_distinguishes_overloaded_routines() -> Result<(), Box<dyn Error>> {
    let catalog = |edges| serde_path_to_error::deserialize::<_, Catalog>(json!({"names":["data","api","web"],"edges":edges,"reserved":false,"unsupported":[]}));
    let plan = |schema: &str, steps| -> Result<SchemaPlan, Box<dyn Error>> {
        let bytes = serde_json::to_vec(&json!({"source_fingerprint":{"hash":"observed"},"groups":[{"steps":steps}],"hazards":[]}))?;
        SchemaPlan::decode(schema.to_owned(), bytes)?.ok_or_else(|| "expected an executable plan".into())
    };
    let field = json!({"dependent":"api","prerequisite":"data","kind":"type","object":"data.status"});
    let method = json!({"dependent":"web","prerequisite":"data","kind":"routine","object":"data.f","signature":"(text)","view":"web.page"});
    let page = json!({"dependent":"web","prerequisite":"api","kind":"relation","object":"api.listing","view":"web.page"});
    let live = catalog(json!([field, method, page]))?;
    let desired = catalog(json!([method, page]))?;
    let release = plan("api", json!([{"type":"view","operation":"alter","path":"api.listing","sql":"CREATE OR REPLACE VIEW listing AS SELECT 1"}]))?;
    let drop = |parameter| {
        plan(
            "data",
            json!([
                {"type":"function","operation":"alter","path":"data.f","sql":format!("DROP FUNCTION IF EXISTS f({parameter});")},
                {"type":"domain","operation":"drop","path":"data.status","sql":"DROP DOMAIN status"}
            ]),
        )
    };
    let apply = |data| live.order(&desired, PORTFOLIO, [("api", release.clone()), ("data", data)].into(), &BTreeSet::new());
    assert_eq!(apply(drop("integer")?)?.into_iter().map(|step| step.schema).collect::<Vec<_>>(), ["api", "data"]);
    assert_matches!(apply(drop("text")?), Err(ShareFailure::SchemaDependency { object, dependent, .. }) if object == "data.f" && dependent == "web");
    let reconnected = catalog(json!([{"dependent":"api","prerequisite":"data","kind":"relation","object":"data.new_table"}]))?;
    let plans = [("api", release), ("data", drop("integer")?)].into();
    assert_matches!(live.order(&reconnected, PORTFOLIO, plans, &BTreeSet::new()), Err(ShareFailure::SchemaCycle { schemas, .. }) if schemas == ["api","data"]);
    Ok(())
}

#[test]
fn native_schema_plan_keeps_executable_bytes_and_identifies_removed_dependencies() -> Result<(), Box<dyn Error>> {
    let schema = "accounting";
    let native = br#"{
        "version":"1.0", "pgschema_version":"2.0.2", "source_fingerprint":{"hash":"before"},
        "groups":[{"steps":[
            {"type":"table","operation":"drop","path":"accounting.old_orders","sql":"DROP TABLE accounting.old_orders"},
            {"type":"table.column","operation":"drop","path":"accounting.orders.old_code","sql":"ALTER TABLE accounting.orders DROP COLUMN old_code"},
            {"type":"table.column","operation":"alter","path":"accounting.orders.total","sql":"ALTER TABLE accounting.orders ALTER COLUMN total TYPE numeric"},
            {"type":"table.index","operation":"drop","path":"accounting.orders_total_idx","sql":"DROP INDEX accounting.orders_total_idx"}
        ]},{"steps":[
            {"type":"materialized_view","operation":"recreate","path":"accounting.monthly","sql":"DROP MATERIALIZED VIEW accounting.monthly"},
            {"type":"sequence","operation":"drop","path":"accounting.legacy_id","sql":"DROP SEQUENCE accounting.legacy_id"},
            {"type":"view","operation":"create","path":"accounting.open_orders","sql":"CREATE VIEW accounting.open_orders AS SELECT total FROM accounting.orders"}
        ]}],
        "hazards":[
            {"kind":"drop-table","path":"accounting.old_orders"},
            {"kind":"alter-column-type","path":"accounting.orders.total"},
            {"kind":"drop-column","path":"accounting.orders.old_code"},
            {"kind":"drop-sequence","path":"accounting.legacy_id"}
        ]
    }"#;
    let plan = SchemaPlan::decode(schema.to_owned(), native.to_vec())?.ok_or("empty executable schema plan")?;
    assert_eq!((plan.schema.as_str(), plan.native(), plan.source_fingerprint()), (schema, native.as_slice(), "before"));
    assert_eq!(plan.removals().collect::<BTreeSet<_>>(), ["accounting.old_orders", "accounting.orders.old_code", "accounting.monthly", "accounting.legacy_id"].into());
    let hazards = plan.hazards().map(|SchemaHazard { kind, path }| (path.as_str(), *kind)).collect::<BTreeMap<_, _>>();
    assert_eq!(
        hazards,
        [
            ("accounting.old_orders", SchemaRisk::DropTable),
            ("accounting.orders.total", SchemaRisk::AlterColumnType),
            ("accounting.orders.old_code", SchemaRisk::DropColumn),
            ("accounting.legacy_id", SchemaRisk::DropSequence),
        ]
        .into()
    );

    let catalog = serde_path_to_error::deserialize::<_, Catalog>(json!({"names":["accounting"],"edges":[],"reserved":false,"unsupported":[]}))?;
    for groups in [json!(null), json!([]), json!([{"steps":[]}])] {
        let bytes = serde_json::to_vec(&json!({"source_fingerprint":{"hash":"before"},"groups":groups,"hazards":[{"kind":"drop-type","path":"accounting.status"}]}))?;
        let risk = SchemaPlan::decode(schema.to_owned(), bytes)?.ok_or("lost a hazard without executable steps")?;
        let queue = BTreeMap::from([(schema, risk)]);
        assert_matches!(
            catalog.order(&catalog, PORTFOLIO, queue.clone(), &BTreeSet::new()),
            Err(ShareFailure::SchemaHazards { hazards: denied, .. }) if denied.first().kind == SchemaRisk::DropType && denied.first().path == "accounting.status"
        );
        assert_eq!(catalog.order(&catalog, PORTFOLIO, queue, &[SchemaRisk::DropType].into())?, []);
    }
    let no_changes = br#"{"source_fingerprint":{"hash":"before"},"groups":null,"hazards":[]}"#;
    assert!(SchemaPlan::decode(schema.to_owned(), no_changes.to_vec())?.is_none());
    let malformed = br#"{"source_fingerprint":{"hash":"before"},"groups":[{"steps":17}],"hazards":[]}"#;
    assert_matches!(SchemaPlan::decode(schema.to_owned(), malformed.to_vec()), Err(error) if error.path().to_string() == "groups[0].steps");
    Ok(())
}

// --- [DATABASES] -----------------------------------------------------------------------

fn held(owner: &str, structure: DatabaseStructure) -> Database { Database { owner: owner.to_owned(), structure, claimed: true, granted: true, temp: Some(1_048_576), ..Database::default() } }

fn grant(structured: bool) -> Change { Change::Grant { database: PORTFOLIO.to_owned(), structured } }

fn extensions() -> Change { Change::Extensions { database: PORTFOLIO.to_owned(), extensions: [Extension::from("vector")].into() } }

fn structured() -> Change {
    Change::Apply { database: PORTFOLIO.to_owned(), structure: Structure::Declared { files: files(&SAMPLE).into_iter().collect(), allow: BTreeSet::new() }, hash: DIGEST.to_owned() }
}

#[rstest]
#[case::fresh_with_extension(true, None, true, None, vec![
    Change::CreateDatabase { name: PORTFOLIO.to_owned(), owner: MIGRATOR.to_owned() },
    extensions(), grant(true), Change::Bound { database: PORTFOLIO.to_owned(), temp: 1_048_576 }, structured()
])]
#[case::fresh_inheriting_extension(true, None, false, None, vec![
    Change::CreateDatabase { name: PORTFOLIO.to_owned(), owner: MIGRATOR.to_owned() },
    grant(true), Change::Bound { database: PORTFOLIO.to_owned(), temp: 1_048_576 }, structured()
])]
#[case::taking_ownership_on_gaining_structure(true, Some(held(PORTFOLIO, DatabaseStructure::Empty)), true, None, vec![
    Change::Own { database: PORTFOLIO.to_owned(), owner: MIGRATOR.to_owned() }, extensions(), grant(true), structured()
])]
#[case::recovering_pending_structure(true, Some(held(MIGRATOR, DatabaseStructure::Pending)), false, None, vec![structured()])]
#[case::matching_receipt_still_checks_the_live_schema(true, Some(held(MIGRATOR, DatabaseStructure::Applied(DIGEST.to_owned()))), false, None, vec![structured()])]
#[case::already_applied_adding_extension(true, Some(held(MIGRATOR, DatabaseStructure::Applied(DIGEST.to_owned()))), true, None, vec![extensions(), grant(true), structured()])]
#[case::already_applied_losing_grants(true, Some(Database { granted: false, ..held(MIGRATOR, DatabaseStructure::Applied(DIGEST.to_owned())) }), false, None, vec![grant(true), structured()])]
#[case::selecting_extension_path_before_install_then_configuring_the_database(
    true, Some(Database { extension_path: Some("/srv/extensions-old".to_owned()), settings_drift: true, ..held(MIGRATOR, DatabaseStructure::Applied("earlier-receipt".to_owned())) }),
    false, Some(BTreeMap::from([("extension_control_path".to_owned(), Setting::Text("/srv/extensions-next".to_owned())), ("jit".to_owned(), Setting::Boolean(false))])),
    vec![
        Change::ExtensionPath { database: PORTFOLIO.to_owned(), setting: Some("/srv/extensions-next".to_owned()) }, extensions(),
        Change::Configure {
            database: PORTFOLIO.to_owned(),
            settings: [("extension_control_path".to_owned(), Setting::Text("/srv/extensions-next".to_owned())), ("jit".to_owned(), Setting::Boolean(false))].into(),
        },
        grant(true), structured()
    ]
)]
#[case::resetting_extension_path_before_install_then_configuring_the_database(
    true, Some(Database { extension_path: Some("/srv/extensions-old".to_owned()), settings_drift: true, ..held(MIGRATOR, DatabaseStructure::Applied(DIGEST.to_owned())) }),
    false, Some(BTreeMap::from([("jit".to_owned(), Setting::Boolean(false))])),
    vec![
        Change::ExtensionPath { database: PORTFOLIO.to_owned(), setting: None }, extensions(),
        Change::Configure { database: PORTFOLIO.to_owned(), settings: [("jit".to_owned(), Setting::Boolean(false))].into() },
        grant(true), structured()
    ]
)]
#[case::fresh_without_structure(false, None, false, None, vec![
    Change::CreateDatabase { name: PORTFOLIO.to_owned(), owner: PORTFOLIO.to_owned() },
    grant(false), Change::Bound { database: PORTFOLIO.to_owned(), temp: 1_048_576 }
])]
#[case::explicit_temporary_file_limit_supersedes_the_disk_budget(
    false, None, false, Some([("temp_file_limit".to_owned(), Setting::Text("15MB".to_owned()))].into()), vec![
        Change::CreateDatabase { name: PORTFOLIO.to_owned(), owner: PORTFOLIO.to_owned() },
        Change::Configure { database: PORTFOLIO.to_owned(), settings: [("temp_file_limit".to_owned(), Setting::Text("15MB".to_owned()))].into() },
        grant(false)
    ]
)]
#[case::empty_when_losing_structure(false, Some(held(MIGRATOR, DatabaseStructure::Empty)), false, None, vec![
    Change::Own { database: PORTFOLIO.to_owned(), owner: PORTFOLIO.to_owned() }, grant(false)
])]
#[case::existing_data_under_the_runtime_role(false, Some(held(PORTFOLIO, DatabaseStructure::Existing)), false, None, vec![])]
#[case::unclaimed_database_refreshes_grants(false, Some(Database { claimed: false, ..held(PORTFOLIO, DatabaseStructure::Existing) }), false, None, vec![grant(false)])]
fn database_changes_keep_native_prerequisites_in_order(
    #[case] wants_schema: bool,
    #[case] database: Option<Database>,
    #[case] upgrade: bool,
    #[case] settings: Option<BTreeMap<String, Setting>>,
    #[case] expected: Vec<Change>,
) -> Result<(), Box<dyn Error>> {
    let owner = owner("portfolio")?;
    let schema = files(&SAMPLE);
    let requested_extensions = wants_schema.then(|| Extension::from("vector")).into_iter().collect();
    let settings = settings.unwrap_or_default();
    let wanted = Desired {
        folder: wants_schema.then_some(Declaration { files: &schema, allow: const { &BTreeSet::new() } }),
        extensions: &requested_extensions,
        settings: &settings,
        ..requested(&owner, PORTFOLIO)
    };
    let proposals = upgrade.then(|| ExtensionChange { name: "vector".to_owned(), installed: None, version: "0.8.2".to_owned(), dependency: false });
    let observed = Server {
        free: Some(FREE * 2),
        extension_changes: [(PORTFOLIO.to_owned(), proposals.into_iter().collect())].into(),
        shares: [(PORTFOLIO.to_owned(), Observed { database, ..Observed::default() })].into(),
        ..server(Capacity { max_connections: 14, ..CAPACITY })
    };
    let got = plan(&[wanted], &observed, None, NonZero::<usize>::MIN, &Subject::Local).map_err(ShareFailure::Refused)?;
    assert_eq!(got.steps.into_iter().filter(|step| matches!(step.target(), Target::Database(_))).collect::<Vec<_>>(), expected, "{wanted:?} with {observed:?}");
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
        Desired { folder: Some(Declaration { files: &schema, allow: const { &BTreeSet::new() } }), ..requested(&portfolio, PORTFOLIO) },
        requested(&occupied, "occupied_db"),
        requested(&adoptable, "adoptable_db"),
        requested(&new, "new_db"),
    ];
    let roles = [
        ("shop_db", Login::Draining, Some(15)),
        ("shop_db_owner", Login::Passed, None),
        ("shop_db_read", Login::Retired, Some(9)),
        (PORTFOLIO, Login::Passed, Some(15)),
        (MIGRATOR, Login::Refused, None),
        ("portfolio_db_read", Login::Passed, None),
        ("occupied_db", Login::Occupied, None),
        ("occupied_db_read", Login::Passed, None),
        ("adoptable_db", Login::Adoptable, Some(15)),
        ("adoptable_db_read", Login::Passed, None),
        ("old_db", Login::Refused, None),
        ("old_db_owner", Login::Retired, None),
        ("foreign_db", Login::Occupied, None),
    ]
    .into_iter()
    .map(|(role, login, connections)| (role.to_owned(), Role { login, connections }))
    .collect();
    let observed = Server {
        shares: BTreeMap::from([
            ("account".to_owned(), Observed { roles, database: None }),
            ("old_db".to_owned(), Observed { database: Some(held("old_db", DatabaseStructure::Existing)), ..Observed::default() }),
        ]),
        ..server(Capacity { max_connections: 100, ..CAPACITY })
    };
    let planned = plan(&wanted, &observed, None, NonZero::<usize>::MIN, &Subject::Local).map_err(ShareFailure::Refused)?;
    let first_database = planned.steps.iter().position(|step| matches!(step.target(), Target::Database(_))).ok_or("missing database work")?;
    let (role_steps, database_steps) = planned.steps.split_at(first_database);
    let changes = role_steps.iter().filter(|step| !matches!(step, Change::Limit { .. })).cloned().collect::<Vec<_>>();
    let expected = [
        Change::CreateRole { role: "new_db".to_owned() },
        Change::CreateRole { role: "new_db_read".to_owned() },
        Change::Retire { role: "old_db".to_owned() },
        Change::ResetPassword { role: MIGRATOR.to_owned() },
        Change::EnableLogin { role: "shop_db".to_owned() },
        Change::Retire { role: "shop_db_owner".to_owned() },
        Change::EnableLogin { role: "shop_db_read".to_owned() },
    ];
    assert_eq!(changes, expected);
    let limited = role_steps
        .iter()
        .filter_map(|step| match step {
            Change::Limit { role, connections } => Some((role.as_str(), *connections)),
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        limited,
        [("adoptable_db", 15), ("adoptable_db_read", 3), ("new_db", 15), ("new_db_read", 3), ("occupied_db_read", 3), (MIGRATOR, 2), ("portfolio_db_read", 3), ("shop_db_read", 3)].into(),
        "fourteen backends and one direct maintenance session for each runtime role, with known matching limits retained"
    );
    assert!(database_steps.iter().all(|step| matches!(step.target(), Target::Database(database) if database != "old_db")), "database work follows role repair and preserves the retired share's data");
    Ok(())
}

// --- [SERVER CONFIGURATION] -------------------------------------------------------------

#[test]
fn a_server_configuration_plan_distinguishes_restart_reload_and_overrides() -> Result<(), Box<dyn Error>> {
    let server = "primary";
    let desired = [
        ("max_connections".to_owned(), "220".to_owned()),
        ("log_min_duration_statement".to_owned(), "250ms".to_owned()),
        ("log_disconnections".to_owned(), "on".to_owned()),
        ("log_connections".to_owned(), "receipt".to_owned()),
    ]
    .into();
    let identity = 7_519_405_218_081_764_213_u64;
    let mut catalog = json!({
        "system": identity,
        "declared": {
            "max_connections": "150", "log_min_duration_statement": "500ms",
            "log_connections": "receipt", "log_disconnections": "off", "log_lock_waits": "on"
        },
        "contexts": {
            "max_connections": "postmaster", "log_min_duration_statement": "superuser",
            "log_connections": "superuser-backend", "log_disconnections": "superuser-backend",
            "log_lock_waits": "superuser", "shared_buffers": "postmaster", "block_size": "internal"
        },
        "overrides": ["track_activities"],
        "pending": ["shared_buffers"],
        "loaded": false
    });
    let observed = ServerSettings::read(&serde_json::to_vec(&catalog)?)?;
    let Changes { reload, restart, reconnect, loaded } = observed.plan(server, &desired, Some(identity))?;
    assert_eq!(
        (reload, restart, reconnect, loaded),
        (
            ["log_disconnections", "log_lock_waits", "log_min_duration_statement"].map(str::to_owned).into(),
            ["max_connections", "shared_buffers"].map(str::to_owned).into(),
            ["log_disconnections"].map(str::to_owned).into(),
            false,
        )
    );
    let unavailable = [("block_size".to_owned(), "4096".to_owned()), ("nonexistent_setting".to_owned(), "on".to_owned())].into();
    assert_matches!(
        ServerSettings::read(&serde_json::to_vec(&catalog)?)?.plan(server, &unavailable, Some(identity)),
        Err(ShareFailure::UnavailableSettings { server: subject, settings })
            if subject == server && settings.iter().map(String::as_str).eq(["block_size", "nonexistent_setting"])
    );
    *catalog.get_mut("overrides").ok_or("missing override list")? = json!(["max_connections", "track_activities", "zirbana.revision"]);
    let answer = serde_json::to_vec(&catalog)?;
    assert_matches!(
        ServerSettings::read(&answer)?.plan(server, &desired, Some(identity)),
        Err(ShareFailure::ConfigurationOverrides { server: subject, settings })
            if subject == server && settings.iter().map(String::as_str).eq(["max_connections", "zirbana.revision"])
    );
    assert_matches!(
        ServerSettings::read(&answer)?.plan(server, &desired, Some(identity + 1)),
        Err(ShareFailure::ClusterMismatch { server: subject, expected, found }) if subject == server && expected == identity + 1 && found == identity
    );
    Ok(())
}
