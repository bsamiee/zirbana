use core::error::Error;
use core::iter;
use std::collections::BTreeSet;
use std::process::{Command, Stdio};

use bollard::models::VolumeCreateRequest;
use nonempty_collections::nebts;
use rstest::rstest;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana_deployment::development::guest::Needed;
use zirbana_deployment::inventory::Inventory;
use zirbana_deployment::report::local::{Effect, guest, stated};
use zirbana_deployment::report::{self, Plan};
use zirbana_deployment::{DeploymentError, Recovery};
use zirbana_docker::projects::plan;
use zirbana_docker::projects::replacement::Handover;
use zirbana_placement::selection;
use zirbana_placement_tests::{changed, deployed, observed};
use zirbana_project_tests::decode;
use zirbana_provisioning::graph::{Action, Change, Charge, DataEffect, Graph, Interruption, Reason};
use zirbana_registry::credentials::HostCredential;
use zirbana_registry::{Credential, PinnedImage};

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
    let (plan, pull) = (reviewed(Inventory::default())?, Effect::of(&plan::Change::Pull(signed()?)));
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
        plan::Change::CreateVolume(Box::<VolumeCreateRequest>::default()),
        plan::Change::Settle { name: "web".to_owned(), handover: Handover::Complete },
        plan::Change::Remove { resource: plan::Resource::Container("old".to_owned()), id: "old".to_owned() },
    ].iter().filter_map(Effect::of).collect(),
    Reason::Requested,
    Interruption::Service
)]
fn a_change_interrupts_as_much_as_the_worst_of_its_effects(#[case] effects: Vec<Effect>, #[case] reason: Reason, #[case] interruption: Interruption) {
    let planned = stated(Change { address: "machine:local/runtime", action: Action::Check, reason: Reason::Standing, work: Value::Null, .. }, &effects);
    assert_eq!((planned.action, planned.reason, planned.interruption), (Action::Update, reason, interruption), "{effects:?}");
}

#[rstest]
#[case::alone(json!([]), 0, &[])]
#[case::beside_an_app_that_asks_for_sign_in(json!([{ "id": "app:desk", "source": { "node": { "path": "apps/desk" } }, "resources": { "login": { "identity": {} } } }]), 69, &["app:desk"])]
fn a_local_plan_names_the_servers_and_databases_it_makes_while_docker_is_absent(#[case] beside: Value, #[case] status: i32, #[case] unresolved: &[&str]) -> Result<(), Box<dyn Error>> {
    let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, TempDir::new_in("/tmp")?);
    let shop = json!({ "id": "app:shop", "source": { "node": { "path": "apps/shop" } }, "resources": { "db": { "postgres": {} } } });
    let apps = iter::once(shop).chain(beside.as_array().cloned().unwrap_or_default()).collect::<Vec<_>>();
    let definition = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": "studio", "apps": apps });
    fs_err::write(root.path().join("backend.ts"), format!("export default {definition};\n"))?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
    command.args(["plan", "--json"]).current_dir(&root).env("HOME", home.path()).env("DOCKER_HOST", format!("unix://{}", home.path().join("docker.sock").display()));
    let output = command.env_remove("DOCKER_CONTEXT").stdin(Stdio::null()).output()?;
    let failure = String::from_utf8_lossy(&output.stderr);
    let report = zirbana::decoding::read::<Value>(&output.stdout).map_err(|error| format!("{error}: {failure}"))?;
    let changes = report.get("changes").and_then(Value::as_array).into_iter().flatten().filter(|change| change.get("action") == Some(&json!("create")));
    let created = changes.filter_map(|change| change.get("address")?.as_str()).collect::<BTreeSet<_>>();
    let wanted = BTreeSet::from(["app:shop/database:db", "instance:main-app-shop-db/runtime"]);
    assert!(wanted.is_subset(&created) && unresolved.iter().all(|address| report.to_string().contains(address)), "{report}");
    assert_eq!((output.status.code(), report.get("observed")), (Some(status), Some(&Value::Null)), "{failure}");
    Ok(())
}
