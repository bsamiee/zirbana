use core::error::Error;
use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};

use axum::{Json, Router};
use bollard::models::VolumeCreateRequest;
use jiff::Timestamp;
use nonempty_collections::nebts;
use proptest::prelude::{ProptestConfig, prop_assert_eq};
use proptest::property_test;
use proptest::sample::Index;
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::runtime::Builder;
use tokio_util::task::AbortOnDropHandle;
use zirbana::literal;
use zirbana::machine::{Capacity, Identity};
use zirbana::project::Document;
use zirbana::provider::incus;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_deployment::development::guest::Needed;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::inventory::Inventory;
use zirbana_deployment::plan::{Apps, Proposal};
use zirbana_deployment::report::local::{Effect, guest, stated};
use zirbana_deployment::report::{self, Plan};
use zirbana_deployment::state::ClaimStore;
use zirbana_deployment::{DeploymentError, Recovery};
use zirbana_docker::projects::plan::{Change as Docker, Resource};
use zirbana_docker::projects::replacement::Handover;
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::selection::{self, Role, Selection};
use zirbana_placement_tests::{Backend, backends, changed, deployed, observed};
use zirbana_project_tests::decode;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::{Action, Change, Charge, DataEffect, Graph, Interruption, Reason};
use zirbana_registry::credentials::HostCredential;
use zirbana_registry::{Credential, PinnedImage};
use zirbana_state::{Files, Holder, Scope, StateFailure};

// --- [VALUES] --------------------------------------------------------------------------

const PRODUCTION: &str = r#"{
    "schema": "<version>",
    "backend": "studio",
    "apps": [
        { "id": "app:blog", "source": { "node": { "path": "apps/blog" } }, "resources": { "db": { "postgres": {} } } },
        {
            "id": "app:shop",
            "source": { "node": { "path": "apps/shop" } },
            "resources": { "db": { "postgres": {} } },
            "settings": { "banner": "value withheld", "private": { "secret": {} }, "title": "value withheld" },
            "processes": { "migrate": { "entry": ["npm", "run", "migrate"], "run": "release" }, "web": { "port": 3000 } }
        }
    ],
    "environments": [{
        "id": "environment:production",
        "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "203.0.113.7" } } }],
        "hosted": [{ "digitalocean.postgres": { "region": "nyc3", "size": "db-s-2vcpu-4gb" } }],
        "instances": [{ "id": "instance:main", "service": "postgres" }],
        "containers": [{ "id": "container:search", "image": "busybox:1.37.0", "env": { "TOKEN": "value withheld" } }],
        "overrides": [{ "app": "app:shop", "settings": { "banner": "value withheld" } }]
    }]
}"#;

// --- [FIXTURES] ------------------------------------------------------------------------

fn signed() -> Result<PinnedImage, Box<dyn Error>> {
    let credential = Credential::Password("registry-reader".to_owned(), "pull-only-fixture".into());
    Ok(PinnedImage::new(&"ghcr.io/acme/search:2".parse()?, format!("sha256:{}", "9".repeat(64)).parse()?, Some(HostCredential { host: "ghcr.io".parse()?, credential })))
}

fn reviewed(inventory: Inventory) -> Result<Plan, Box<dyn Error>> {
    let document = decode(PRODUCTION)?;
    let environment = document.environments.first().ok_or("the production environment")?;
    let standing = selection::Change { chosen: Some(nebts!["app:blog".parse()?, "container:search".parse()?]), .. };
    let before = changed(&document, environment, standing, observed(environment))?;
    let placement = changed(&document, environment, selection::Change { chosen: Some(nebts!["app:shop".parse()?]), .. }, deployed(&before, observed(environment)))?;
    let mut plan = Plan::named(&document, environment, &placement, &[signed()?], inventory);
    if let report::Scope::Named { selection, .. } = &mut plan.scope {
        selection.clone_from(&placement.selection);
    }
    Ok(plan)
}

fn change(address: &str, action: Action, reason: Reason, work: Value, (interruption, data): (Interruption, DataEffect)) -> Result<Change<Address, Value>, Box<dyn Error>> {
    Ok(Change { address: address.parse()?, action, reason, work, interruption, data, cost: Some(Vec::new()), .. })
}

fn edit(running: bool) -> Vec<Effect> {
    let settings = Map::from_iter([("cpus".to_owned(), json!(4))]);
    guest(&Needed { needs_tools: false, change: Some(if running { zirbana_lima::Change::Restart(settings) } else { zirbana_lima::Change::Edit(settings) }) }, &[])
}

async fn planned(home: &Path, document: &Document, apps: &Apps) -> Result<Option<(Graph<Address, Value>, Selection)>, DeploymentError> {
    let host = Host {
        root: home.join("backend"),
        home: home.to_owned(),
        path: OsString::new(),
        engine: Engine::read(home.join("engine"))?,
        auth_config: None,
        doppler_token: None,
        started: Timestamp::now(),
    };
    let proposal = Proposal::prepare(&Run::new("plan", host.started), document, &literal!(Name, "production"), apps, &host).await?;
    let is_apart = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Unreachable { .. } | PlacementConflict::Count { .. });
    let is_separated = |unplaced: &PlanError| matches!(unplaced, PlanError::Conflicts(conflicts) if conflicts.iter().all(is_apart));
    match proposal.report() {
        Plan { changes: Some(changes), scope: report::Scope::Named { selection, .. }, .. } => Ok(Some((changes.clone(), selection.clone()))),
        Plan { scope: report::Scope::Named { inventory, .. }, .. } if matches!(&inventory.unscheduled, Some(DeploymentError::Foreign(unplaced)) if unplaced.downcast_ref().is_some_and(is_separated)) =>
            Ok(None),
        unplanned => Err(DeploymentError::Reported(unplanned.to_string())),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REVIEW]

#[test]
fn a_plan_names_each_change_with_its_cause_its_effects_and_who_else_is_affected() -> Result<(), Box<dyn Error>> {
    let charge = Charge { amount: 30.into(), currency: "USD".to_owned(), per: Some("month".to_owned()) };
    let resized = Reason::Declared(BTreeSet::from(["provider".to_owned()]));
    let server = change("instance:main/runtime", Action::Update, resized, json!({ "provider": "db-s-2vcpu-4gb" }), (Interruption::Connections, DataEffect::Retained))?;
    let whole = change("instance:main", Action::Check, Reason::Standing, Value::Null, (Interruption::None, DataEffect::None))?;
    let database = change("app:shop/database:db", Action::Create, Reason::Missing, json!({ "name": "shop_db" }), (Interruption::None, DataEffect::None))?;
    let task = change("app:shop/process:migrate", Action::Run, Reason::Required("app:shop".to_owned()), Value::Null, (Interruption::None, DataEffect::Unknown))?;
    let removal = change("app:old/release", Action::Remove, Reason::Undeclared, Value::Null, (Interruption::Service, DataEffect::Retained))?;
    let changes = [
        Change { dependencies: [server.address.clone()].into(), ..whole.clone() },
        Change { part_of: Some(whole.address), ..database.clone() },
        Change { after: [task.address.clone()].into(), ..removal },
        Change { dependencies: [database.address].into(), ..task },
        Change { cost: Some(vec![charge]), ..server },
    ];
    let plan = Plan { changes: Some(Graph::new(changes, [])?), ..reviewed(Inventory::default())? };
    let shown = plan.to_string();
    let blocks = shown.lines().fold(Vec::<String>::new(), |mut blocks, line| {
        match blocks.last_mut().filter(|_| line.starts_with(' ')) {
            Some(block) => block.push_str(line),
            None => blocks.push(line.to_owned()),
        }
        blocks
    });
    let facts: [&[&str]; 9] = [
        &["update instance:main/runtime", "provider", "db-s-2vcpu-4gb", "connections", "retained", "30 USD"],
        &["create app:shop/database:db", "shop_db", "after: instance:main/runtime"],
        &["run app:shop/process:migrate", "app:shop", "unknown", "after: app:shop/database:db"],
        &["remove app:old/release", "service", "after: app:shop/process:migrate"],
        &["total", "30 USD"],
        &["affected app:blog/database:db", "instance:main"],
        &["affected app:blog", "app:blog/database:db"],
        &["app shop", "ZIRBANA_BANNER from environment", "ZIRBANA_TITLE from declaration", "ZIRBANA_PRIVATE from ZIRBANA_APP_SHOP__PRIVATE"],
        &["image ghcr.io/acme/search:2", "credential of ghcr.io"],
    ];
    let missing = facts.iter().filter(|facts| !blocks.iter().any(|block| facts.iter().all(|fact| block.contains(fact)))).collect::<Vec<_>>();
    assert_eq!(missing, Vec::<&&[&str]>::new(), "{shown}");
    Ok(())
}

#[test]
fn a_plan_shows_neither_a_credential_nor_the_value_of_a_setting() -> Result<(), Box<dyn Error>> {
    let (plan, pull) = (reviewed(Inventory::default())?, Effect::of(&Docker::Pull(signed()?)));
    let shown = format!("{plan}{plan:?}{}{pull:?}", serde_json::to_string(&plan)?);
    let exposed = ["registry-reader", "pull-only-fixture", "value withheld"].into_iter().filter(|value| shown.contains(value)).collect::<Vec<_>>();
    assert_eq!((pull.is_some(), exposed), (true, Vec::new()), "{shown}");
    Ok(())
}

#[test]
fn a_partial_plan_advises_the_recovery_of_the_failure_that_has_one() -> Result<(), Box<dyn Error>> {
    let mut unread = Inventory::default();
    unread.failures.extend([DeploymentError::Reported("no answer".to_owned()), DeploymentError::IncompleteBackup.at(Segment::Environment(literal!(Name, "production")))]);
    let plan = reviewed(unread)?;
    assert!(plan.partial(), "{plan}");
    assert_eq!(DeploymentError::PartialPlan(Box::new(plan)).recovery(), Some((Recovery::VerifyBackup, Some("production"))));
    Ok(())
}

// --- [LOCAL]

#[rstest]
#[case::start_of_a_stopped_guest(guest(&Needed { needs_tools: false, change: Some(zirbana_lima::Change::Start) }, &[]), Reason::Stopped, Interruption::None)]
#[case::edit_of_a_stopped_guest(edit(false), Reason::Declared(["cpus".to_owned()].into()), Interruption::None)]
#[case::edit_of_a_running_guest(edit(true), Reason::Declared(["cpus".to_owned()].into()), Interruption::Service)]
#[case::removal_beside_smaller_changes(
    [
        Docker::CreateVolume(Box::<VolumeCreateRequest>::default()),
        Docker::Settle { name: "web".to_owned(), handover: Handover::Complete },
        Docker::Remove { resource: Resource::Container("old".to_owned()), id: "old".to_owned() },
    ].iter().filter_map(Effect::of).collect(),
    Reason::Requested,
    Interruption::Service
)]
fn a_change_interrupts_as_much_as_the_worst_of_its_effects(#[case] effects: Vec<Effect>, #[case] reason: Reason, #[case] interruption: Interruption) {
    let planned = stated(Change { address: "machine:local/runtime", action: Action::Check, reason: Reason::Standing, work: Value::Null, .. }, &effects);
    assert_eq!((planned.action, planned.reason, planned.interruption), (Action::Update, reason, interruption), "{effects:?}");
}

#[test]
fn a_local_plan_names_the_servers_and_databases_it_makes_while_docker_is_absent() -> Result<(), Box<dyn Error>> {
    let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, TempDir::new_in("/tmp")?);
    let shop = json!({ "id": "app:shop", "source": { "node": { "path": "apps/shop" } }, "resources": { "db": { "postgres": {} } } });
    let definition = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": "studio", "apps": [shop] });
    fs_err::write(root.path().join("backend.ts"), format!("export default {definition};\n"))?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
    command.args(["plan", "--json"]).current_dir(&root).env("HOME", home.path()).env("DOCKER_HOST", format!("unix://{}", home.path().join("docker.sock").display()));
    let output = command.env_remove("DOCKER_CONTEXT").stdin(Stdio::null()).output()?;
    let failure = String::from_utf8_lossy(&output.stderr);
    let report = zirbana::decoding::read::<Value>(&output.stdout).map_err(|error| format!("{error}: {failure}"))?;
    let changes = report.get("changes").and_then(Value::as_array).into_iter().flatten().filter(|change| change.get("action") == Some(&json!("create")));
    let created = changes.filter_map(|change| change.get("address")?.as_str()).collect::<BTreeSet<_>>();
    let wanted = BTreeSet::from(["app:shop/database:db", "instance:main-app-shop-db/runtime"]);
    assert_eq!((output.status.code(), report.get("observed"), created), (Some(0), Some(&Value::Null), wanted), "{failure}");
    Ok(())
}

// --- [SELECTION]

#[property_test(config = ProptestConfig::with_cases(8))]
fn a_plan_for_one_app_changes_all_it_includes_and_no_other_record(#[strategy = backends()] backend: Backend, standing: [bool; 4], chosen: Index) {
    let mut document = backend.document;
    let apps = document.apps.iter().map(|app| app.id.clone()).collect::<Vec<_>>();
    let (chosen, standing) = (chosen.get(&apps), apps.iter().zip(standing).filter(|(_, stands)| *stands).map(|(app, _)| app.clone()).collect::<Apps>());
    let planning = async {
        let home = TempDir::new_in("/tmp")?;
        fs_err::write(home.path().join("engine"), "engine")?;
        let socket = home.path().join("incus.sock");
        let supply = json!({ "cpu": { "architecture": "x86_64", "total": 16 }, "memory": { "total": 64_u64 << 30, "used": 0 }, "resources": {} });
        let answering = Router::new().fallback(Json(json!({ "type": "sync", "metadata": supply })));
        let _peer = AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(&socket)?, answering).into_future()));
        document.hosted.clear();
        for environment in &mut document.environments {
            (environment.zone, environment.ingress) = (None, None);
            environment.routes.clear();
            environment.containers.clear();
            environment.daemons.clear();
            for machine in &mut environment.machines {
                let (cpus, memory_bytes) = (NonZero::new(16), NonZero::new(64 << 30));
                let unallocated = incus::Machine { endpoint: incus::Endpoint::Unix(socket.clone()), project: "studio".to_owned(), cpus, memory_bytes, image: Some("debian/13".to_owned()), .. };
                machine.capacity = Capacity::Incus(unallocated);
                machine.connection.identity = Some(Identity::Agent { key: None, socket: None });
            }
        }
        if !standing.is_empty()
            && let Some((before, _)) = planned(home.path(), &document, &standing).await?
        {
            let store = ClaimStore::new(Files::new(EngineHome::User(home.path()).path(Location::Directory(Directory::Store))), &document.backend, None);
            let [user, host, program, command] = ["1000", "laptop", "zirbana", "apply"].map(str::to_owned);
            let claim = store.open(&literal!(Name, "production"), Scope::everything(), &Holder { user, host, program, command, started: Timestamp::now() }).await?;
            let recording = claim.update(|state| {
                for change in before.changes().filter(|change| change.recorded) {
                    let record = state.records.entry(change.address.clone()).or_default();
                    record.intend(change.action, change.work.clone(), Value::Null);
                    record.complete(Outputs::default());
                }
                Ok::<_, StateFailure>(())
            });
            recording.await?;
            claim.release().await?;
        }
        planned(home.path(), &document, &[chosen.clone()].into()).await
    };
    let planned = Builder::new_current_thread().enable_all().build()?.block_on(planning)?;
    let (changes, selection) = planned.ok_or_else(|| TestCaseError::reject("apps that call each other stand on separate machines"))?;

    let is_included = |address: &Address| iter::successors(Some(address.clone()), Address::parent).any(|above| selection.role(&above) == Some(Role::Included));
    let is_owned = |address: &Address| !matches!(address.segments().first(), Some(Segment::Machine(_)));
    let outside = changes.changes().map(|change| &change.address).filter(|address| is_owned(address) && !is_included(address)).collect::<Vec<_>>();
    let is_planned = |wanted: &Address| changes.iter().any(|change| wanted.contains(&change.address));
    let included = selection.0.iter().filter(|(address, member)| member.role == Role::Included && address.kind() != Kind::Daemon).map(|(address, _)| address);
    let left_out = included.filter(|address| !is_planned(address)).collect::<Vec<_>>();
    prop_assert_eq!((outside, left_out), (Vec::new(), Vec::new()), "changed beside {} and left out of its plan, where {:?} stand", chosen, standing);
}
