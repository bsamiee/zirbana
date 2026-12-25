use core::error::Error;
use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};

use async_trait::async_trait;
use axum::http::StatusCode;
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
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::machine::{Capacity, Identity};
use zirbana::project::Document;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Outcome, Request, Unplugged, google_key, online};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Outcome, Reply, Request, Shelf, Unplugged, online, reply};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::development::guest::Needed;
use zirbana_deployment::disclosure::Kept;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::inventory::Inventory;
use zirbana_deployment::plan::{Apps, Proposal, Target, inspect};
use zirbana_deployment::report::local::{Effect, guest, stated};
use zirbana_deployment::report::{self, Plan};
use zirbana_deployment::state::ClaimStore;
use zirbana_docker::projects::plan;
use zirbana_docker::projects::replacement::Handover;
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::selection::{self, Role, Selection};
use zirbana_placement_tests::{Backend, backends, changed, deployed, observed};
use zirbana_project_tests::decode;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::{Action, Change, Charge, DataEffect, Graph, Interruption, Reason};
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
    Ok(PinnedImage::new(&"ghcr.io/acme/search:2".parse()?, format!("sha256:{}", "9".repeat(64)).parse()?, Some(credential)))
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

async fn placed(home: &Path, document: &Document, apps: &Apps) -> Result<Option<(Graph<Address, Value>, Selection)>, DeploymentError> {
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
    let is_apart = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Unreachable { .. } | PlacementConflict::Parted { .. } | PlacementConflict::Count { .. });
    let is_separated = |unplaced: &PlanError| matches!(unplaced, PlanError::Conflicts(conflicts) if conflicts.iter().all(is_apart));
    match proposal.report() {
        Plan { graph: Some(Kept(changes)), scope: report::Scope::Named { selection, .. }, .. } => Ok(Some((changes.clone(), selection.clone()))),
        Plan { scope: report::Scope::Named { inventory, .. }, .. } if matches!(&inventory.unscheduled, Some(DeploymentError::Foreign(unplaced)) if unplaced.downcast_ref().is_some_and(is_separated)) =>
            Ok(None),
        unplanned => Err(DeploymentError::Reported(unplanned.to_string())),
    }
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
    let plan = Plan { changes: Some(Graph::new(changes, [])?.into()), ..reviewed(Inventory::default())? };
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
        &["affected app:blog/database:db: ", "instance:main"],
        &["affected app:blog: ", "app:blog/database:db"],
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
    assert_eq!((pull.is_empty(), exposed), (false, Vec::new()), "{shown}");
    Ok(())
}

#[test]
fn a_partial_plan_advises_the_recovery_of_the_failure_that_has_one() -> Result<(), Box<dyn Error>> {
    let mut unread = Inventory::default();
    unread.failures.extend([DeploymentError::Reported("no answer".to_owned()), DeploymentError::IncompleteBackup]);
    let plan = reviewed(unread)?;
    assert!(plan.is_partial(), "{plan}");
    assert_eq!(DeploymentError::PartialPlan(Box::new(plan)).advice().map(|advice| advice.to_string()).as_deref(), Some("backup list production"));
    Ok(())
}

// --- [SUPPLIERS]

#[derive(Debug)]
struct Databases(Shelf);

#[async_trait]
impl Cloud for Databases {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        match request.uri().path() {
            "/" => reply(StatusCode::OK, "198.51.100.9\n"),
            "/v2/databases/options" | "/v2/catalog/product-groups/pg/skus" => Answers(digitalocean).answer(request).await,
            _ => self.0.answer(request).await,
        }
    }

    async fn reset(&self) -> Outcome { self.0.reset().await }
}

fn planned(production: &Value, peer: impl Cloud + 'static, read: impl FnOnce(&Plan, Duration) -> Outcome) -> Outcome { planned_after(&[], production, peer, read) }

fn planned_after(applied: &[Value], production: &Value, peer: impl Cloud + 'static, read: impl FnOnce(&Plan, Duration) -> Outcome) -> Outcome {
    let home = TempDir::new_in("/tmp")?;
    let host = Host {
        root: home.path().to_owned(),
        home: home.path().to_owned(),
        path: env::var_os("PATH").unwrap_or_default(),
        engine: Engine::read(env::current_exe()?)?,
        auth_config: None,
        doppler_token: None,
        started: Timestamp::now(),
    };
    let declared = |environment: &Value| decode(&json!({ "schema": "<version>", "backend": "studio", "environments": [environment] }).to_string());
    let (document, applied) = (declared(production)?, applied.iter().map(declared).collect::<Result<Vec<_>, _>>()?);
    temp_env::with_vars(["DIGITALOCEAN_TOKEN", "HOSTINGER_API_TOKEN", "ZIRBANA_MACHINE_EDGE_KEY", "ZIRBANA_MACHINE_VPS_KEY"].map(|name| (name, Some("token"))), || {
        online(peer, async |_| {
            for earlier in &applied {
                let proposal = Proposal::prepare(&Run::new("plan", Timestamp::now()), earlier, &literal!(Name, "production"), &Apps::new(), &host).await?;
                drop(Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()), None)).await?);
            }
            let (run, began) = (Run::new("plan", Timestamp::now()), Instant::now());
            let plan = inspect(&run, &document, &Target::Named(literal!(Name, "production")), &Apps::new(), &host, false).await?;
            read(&plan, began.elapsed())
        })
    })
}

fn hosting(existing: Option<&str>, admits: &[&str]) -> Value {
    let mut server =
        json!({ "id": "instance:main", "service": "postgres", "major": 18, "hosted": { "digitalocean.postgres": { "region": "nyc3", "size": "db-s-2vcpu-4gb", "admits": admits } } });
    server.as_object_mut().into_iter().for_each(|stated| stated.extend(existing.map(|id| ("existing".to_owned(), id.into()))));
    server
}

fn digitalocean(request: &Request<Bytes>) -> Option<Value> {
    let attributes = [("cpu_type", "Shared"), ("vcpu", "2"), ("memory_gb", "4")].map(|(name, value)| json!({ "name": name, "value": value }));
    let size = json!({ "sku": "1-DO-PG", "attributes": attributes,
        "prices": [{ "currency": "USD", "rate": "0.08", "unit": "ITEM_PER_HOUR" }] });
    match request.uri().path() {
        "/" => Some("198.51.100.9\n".into()),
        "/v2/account" => Some(json!({ "account": { "status": "active", "team": { "uuid": "1" } } })),
        "/v2/databases" => Some(json!({ "databases": [] })),
        "/v2/databases/options" => Some(json!({
            "options": { "pg": { "regions": ["nyc3"], "versions": ["18"], "layouts": [{ "num_nodes": 2, "sizes": ["db-s-2vcpu-4gb"] }] } },
            "version_availability": { "pg": [] }
        })),
        "/v2/catalog/product-groups/pg/skus" => Some(json!({ "skus": [size], "next_page_token": "" })),
        path => {
            let id = path.strip_prefix("/v2/databases/").filter(|id| ["open", "closed"].contains(id))?;
            let rules = if id == "open" { json!([]) } else { json!([{ "type": "ip_addr", "value": "203.0.113.7" }]) };
            Some(json!({ "database": { "id": id, "name": "ledger", "engine": "pg", "version": "18", "size": "db-s-2vcpu-4gb", "num_nodes": 1, "region": "nyc3", "status": "online", "rules": rules } }))
        }
    }
}

fn hostinger(request: &Request<Bytes>) -> Option<Value> {
    let price = json!({ "id": "kvm-2-usd-1m", "currency": "USD", "price": 1099, "first_period_price": 1099, "period": 1, "period_unit": "month" });
    match request.uri().path() {
        "/api/billing/v1/catalog" => Some(json!([{ "id": "kvm-2", "name": "KVM 2", "category": "VPS", "prices": [price], "metadata": { "cpus": "2", "memory": "8192", "disk_space": "102400" } }])),
        "/api/vps/v1/data-centers" => Some(json!([{ "id": 9, "name": "phx", "location": "us", "city": "Phoenix", "continent": "North America" }])),
        "/api/vps/v1/virtual-machines" => Some(json!([])),
        _ => None,
    }
}

#[rstest]
#[case::ordered_for_no_machine(None, &[], &["  accepts: 198.51.100.9/32"])]
#[case::ordered_for_a_range(None, &["203.0.113.0/24"], &["  accepts: 203.0.113.0/24"])]
#[case::ordered_for_everybody(None, &["0.0.0.0/0"], &["  accepts: 0.0.0.0/0", "note: instance:main accepts connections from every address, with its password and TLS as the only protection"])]
#[case::standing_without_a_rule(Some("open"), &[], &["note: instance:main accepts connections from every address, with its password and TLS as the only protection"])]
#[case::standing_with_a_rule(Some("closed"), &[], &[])]
fn a_plan_says_who_reaches_a_managed_database(#[case] existing: Option<&str>, #[case] admits: &[&str], #[case] want: &[&str]) -> Outcome {
    planned(&json!({ "id": "environment:production", "instances": [hosting(existing, admits)] }), Answers(digitalocean), |plan, _| {
        let shown = plan.to_string();
        let told = shown.lines().filter(|line| line.contains("accepts")).collect::<BTreeSet<_>>();
        assert_eq!(told, want.iter().copied().collect(), "{shown}");
        Ok(())
    })
}

#[rstest]
#[case::same_range(&["203.0.113.0/24"], &[])]
#[case::range_beside_it(&["203.0.113.0/24", "198.18.0.0/15"], &["update instance:main/runtime", "  accepts: 203.0.113.0/24, 198.18.0.0/15"])]
#[case::another_range(&["198.18.0.0/15"], &["update instance:main/runtime", "  accepts: 198.18.0.0/15", "  closes: 203.0.113.0/24"])]
fn a_changed_admission_of_a_running_server_is_a_change_of_the_plan(#[case] admits: &[&str], #[case] want: &[&str]) -> Outcome {
    let production = |stated: &[&str]| json!({ "id": "environment:production", "instances": [hosting(None, stated)] });
    planned_after(&[production(&["203.0.113.0/24"])], &production(admits), Databases(Shelf::digitalocean(|objects| objects.publish("databases", &json!({ "status": "online" })))), |plan, _| {
        let shown = plan.to_string();
        let told = shown.lines().filter(|line| ["update instance:main/runtime", "  accepts", "  closes"].iter().any(|start| line.starts_with(start)));
        let told = told.map(|line| want.iter().copied().find(|want| line.starts_with(want)).unwrap_or(line)).collect::<BTreeSet<_>>();
        assert_eq!(told, want.iter().copied().collect(), "{shown}");
        Ok(())
    })
}

#[test]
fn what_a_supplier_does_not_report_holds_no_order_back() -> Outcome {
    let vps = json!({ "id": "machine:vps", "capacity": { "hostinger.vps": { "plan": "kvm-2", "dataCenter": 9, "order": { "price": "kvm-2-usd-1m", "template": 1 } } } });
    planned(&json!({ "id": "environment:production", "machines": [vps] }), Answers(hostinger), |plan, _| {
        let orders = plan.changes.iter().flat_map(|graph| graph.changes()).filter(|change| change.address.to_string() == "machine:vps").map(|change| change.action).collect::<Vec<_>>();
        assert_eq!((plan.is_partial(), orders), (false, vec![Action::Create]), "{plan}");
        assert!(plan.to_string().contains("the provider reports no account quota"), "{plan}");
        Ok(())
    })
}

fn volumes(request: &Request<Bytes>) -> Option<Value> {
    match request.uri().path() {
        "/v2/account" => Some(json!({ "account": { "status": "active", "team": { "uuid": "1" } } })),
        "/v2/account/resource_limits" => Some(json!({ "resource_limits": [
            { "product": "volume", "resource": "volume_count", "limit": "2", "unit": "count" },
            { "product": "volume", "resource": "volume_global_capacity_bytes", "limit": "17592186044416", "unit": "bytes" }
        ] })),
        "/v2/volumes" => Some(json!({ "volumes": [{ "id": "logs", "name": "logs", "size_gigabytes": 10, "region": { "slug": "nyc3" } }] })),
        "/v2/catalog/product-groups/volume-volumes/skus" => {
            let price = json!({ "currency": "USD", "unit": "GIB_PER_HOUR", "rate": "0.00015", "monthly_cap": "0.10" });
            Some(json!({ "skus": [{ "sku": "volume", "attributes": [], "prices": [price] }], "next_page_token": "" }))
        }
        _ => None,
    }
}

fn disk(request: &Request<Bytes>) -> Option<Value> {
    const DATA: &str = "projects/shop/zones/us-east1-b/disks/data";
    let kind = "projects/shop/zones/us-east1-b/diskTypes/pd-standard";
    let is_asked = request.uri().path().strip_prefix("/compute/v1/") == Some(DATA);
    is_asked.then(|| json!({ "name": "data", "id": "7", "selfLink": DATA, "zone": "zones/us-east1-b", "type": kind, "status": "READY", "sizeGb": "10" }))
}

#[rstest]
#[case::as_it_was_ordered("pd-standard", false)]
#[case::changed("pd-ssd", true)]
fn a_plan_refuses_another_kind_for_a_disk_that_exists(#[case] kind: &str, #[case] is_refused: bool) -> Outcome {
    let key = google_key("shop")?;
    let web = json!({ "id": "machine:web", "capacity": { "google.compute": { "project": "shop", "zone": "us-east1-b", "machineType": "e2-small" } } });
    let data = json!({ "id": "disk:data", "on": "machine:web", "adopt": "data", "kind": { "name": kind }, "detached": true });
    temp_env::with_var("GOOGLE_SERVICE_ACCOUNT_JSON", Some(key), || {
        planned(&json!({ "id": "environment:production", "machines": [web], "disks": [data] }), Answers(disk), |plan, _| {
            assert_eq!(plan.to_string().contains("has another `kind`"), is_refused, "{plan}");
            Ok(())
        })
    })
}

#[rstest]
#[case::priced_within_it(&["disk:data"], "disk data: volume 0.0015")]
#[case::refused_past_it(&["disk:data", "disk:logs"], "quota volume_count in DigitalOcean 1 has 1 left, and the orders need 2")]
fn a_plan_prices_new_disks_and_adds_up_the_quota_they_take(#[case] disks: &[&str], #[case] want: &str) -> Outcome {
    let web = json!({ "id": "machine:web", "capacity": { "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "nyc3" } } });
    let disks = disks.iter().map(|id| json!({ "id": id, "on": "machine:web", "size": "10GiB", "detached": true })).collect::<Vec<_>>();
    planned(&json!({ "id": "environment:production", "machines": [web], "disks": disks }), Answers(volumes), |plan, _| {
        assert!(plan.to_string().contains(want), "{plan}");
        Ok(())
    })
}

#[test]
fn what_depends_on_an_unreachable_supplier_says_so_once_after_one_look() -> Outcome {
    let edge = json!({ "id": "machine:edge", "adopt": "7", "capacity": { "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "nyc3" } } });
    planned(&json!({ "id": "environment:production", "machines": [edge], "instances": [hosting(None, &[])] }), Unplugged, |plan, waited| {
        let shown = plan.to_string();
        let told = shown.lines().filter(|line| line.starts_with("unresolved: ") && line.contains("DigitalOcean cannot be reached")).collect::<Vec<_>>();
        let once = ["machine:edge", "instance:main"].map(|subject| told.iter().filter(|line| line.contains(subject)).count());
        assert_eq!((once, told.len()), ([1, 1], 2), "{shown}");
        assert!(waited < Duration::from_secs(20), "the plan waited {waited:?} for one supplier");
        Ok(())
    })
}

// --- [LOCAL]

#[rstest]
#[case::start_of_a_stopped_guest(guest(&Needed { needs_tools: false, change: Some(zirbana_lima::Change::Start) }, &[]), Reason::Stopped, Interruption::None)]
#[case::edit_of_a_stopped_guest(edit(false), Reason::Declared(["cpus".to_owned()].into()), Interruption::None)]
#[case::edit_of_a_running_guest(edit(true), Reason::Declared(["cpus".to_owned()].into()), Interruption::Service)]
#[case::removal_beside_smaller_changes(
    [
        plan::Change::CreateVolume(Box::<VolumeCreateRequest>::default()),
        plan::Change::Settle { name: "web".to_owned(), transactions: BTreeMap::from([("web-1".to_owned(), Handover::Complete)]) },
        plan::Change::Remove { resource: plan::Resource::Container("old".to_owned()), id: "old".to_owned() },
    ].iter().flat_map(Effect::of).collect(),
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
    let report = read::<Value>(&output.stdout).map_err(|error| format!("{error}: {failure}"))?;
    let changes = report.get("changes").and_then(Value::as_array).into_iter().flatten().filter(|change| change.get("action") == Some(&json!("create")));
    let created = changes.filter_map(|change| change.get("address")?.as_str()).collect::<BTreeSet<_>>();
    let wanted = BTreeSet::from(["app:shop/database:db", "instance:main-app-shop-db/runtime"]);
    assert!(wanted.is_subset(&created) && unresolved.iter().all(|address| report.to_string().contains(address)), "{report}");
    assert_eq!((output.status.code(), report.get("observed")), (Some(status), Some(&Value::Null)), "{failure}");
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
        let unallocated = json!({ "incus.machine": { "endpoint": { "unix": socket }, "project": "studio", "cpus": 16, "memory": "64GiB", "launch": { "image": "debian/13" } } });
        let unallocated = read::<Capacity>(unallocated.to_string().as_bytes())?;
        document.hosted.clear();
        for environment in &mut document.environments {
            (environment.zone, environment.ingress) = (None, None);
            environment.routes.clear();
            environment.containers.clear();
            environment.daemons.clear();
            for machine in &mut environment.machines {
                machine.capacity = unallocated.clone();
                machine.connection.identity = Some(Identity::Agent { key: None, socket: None });
            }
        }
        if !standing.is_empty()
            && let Some((before, _)) = placed(home.path(), &document, &standing).await?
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
        placed(home.path(), &document, &[chosen.clone()].into()).await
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
