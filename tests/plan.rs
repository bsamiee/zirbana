use core::assert_matches;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::{env, io};

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use axum::{Json, Router};
use bollard::models::{ContainerCreateBody, ContainerUpdateBody, VolumeCreateRequest};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{nebts, nev};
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
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::hosting::{Admission, Instance, ResourceKind};
use zirbana::machine::assets::{Disk, DiskKind};
use zirbana::machine::{Capacity, Connection, Identity, Machine};
use zirbana::provider::{digitalocean, google, hostinger, incus};
use zirbana::quantities::Size;
use zirbana::reference::{Address, Adoption, Kind, Origin, Segment};
use zirbana::{Document, Environment, literal};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Outcome, Reply, Request, Shelf, google_key, online, reply};
use zirbana_deployment::accounts::AssetDetails;
use zirbana_deployment::disclosure::Kept;
use zirbana_deployment::drift::{Field, Reading};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::inventory::Inventory;
use zirbana_deployment::plan::{Apps, Proposal, Target, inspect};
use zirbana_deployment::report::local::{Effect, guest, stated};
use zirbana_deployment::report::{self, Plan, SettingSource};
use zirbana_deployment::requests::{Failure, SuggestedCall};
use zirbana_deployment::state::ClaimStore;
use zirbana_deployment::{Definition, DeploymentError, Language};
use zirbana_docker::projects::plan;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{ContainerSpec, Namespace, Project};
use zirbana_managed_databases::servers::Source;
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::selection::{self, Role, Selection};
use zirbana_placement_tests::{Backend, backends, changed, deployed, observed, solved};
use zirbana_project_tests::decode;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::{Action, Change, Graph, Interruption, Reason};
use zirbana_registry::{Credential, PinnedImage};
use zirbana_state::{Files, Scope};
use zirbana_state_tests::holder;

// --- [FIXTURES] ------------------------------------------------------------------------

const PRODUCTION: &str = r#"{
    "schema": "<version>",
    "backend": "studio",
    "apps": [
        { "id": "app:worker", "source": { "python": { "path": "apps/worker" } } },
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

// --- [IMAGES]

fn signed() -> Outcome<PinnedImage> {
    let credential = Credential::Password("registry-reader".to_owned(), "pull-only-fixture".into());
    Ok(PinnedImage::new(&"ghcr.io/acme/search:2".parse()?, format!("sha256:{}", "9".repeat(64)).parse()?, Some(credential)))
}

// --- [PLACEMENT]

fn reviewed(chosen: Address, inventory: Inventory) -> Outcome<Plan> {
    let document = decode(PRODUCTION)?;
    let environment = document.environments.first().ok_or("the production environment")?;
    let standing = selection::Change { chosen: Some(nebts!["app:blog".parse()?, "app:worker".parse()?, "container:search".parse()?]), .. };
    let before = changed(&document, environment, standing, observed(environment))?;
    let placement = changed(&document, environment, selection::Change { chosen: Some(nebts![chosen]), .. }, deployed(&before, observed(environment)))?;
    Ok(Plan::named(&document, environment, &placement, &[signed()?], inventory))
}

fn host(home: &Path) -> io::Result<Host> {
    let engine = home.join("engine");
    fs_err::write(&engine, "engine")?;
    Ok(Host { root: home.to_owned(), secret_root: None, sql: None, home: home.to_owned(), path: env::var_os("PATH").unwrap_or_default(), engine: Engine::read(engine)?, started: Timestamp::now() })
}

async fn placed(host: &Host, document: &Document, apps: &Apps) -> Result<Option<(Graph<Address, Value>, Selection)>, DeploymentError> {
    let plan = inspect(&Run::new("plan", host.started), document, &Target::Named(literal!(Name, "production")), apps, host, false).await?;
    let is_apart = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Unreachable { .. } | PlacementConflict::Parted { .. } | PlacementConflict::Count { .. });
    let is_separated = |unplaced: &PlanError| matches!(unplaced, PlanError::Conflicts(conflicts) if conflicts.iter().all(is_apart));
    match plan {
        Plan { graph: Some(Kept(changes)), scope: report::Scope::Named { selection, .. }, .. } => Ok(Some((changes, selection))),
        Plan { scope: report::Scope::Named { inventory, .. }, .. } if matches!(&inventory.unscheduled, Some(DeploymentError::Foreign(unplaced)) if unplaced.downcast_ref().is_some_and(is_separated)) =>
            Ok(None),
        unplanned => Err(DeploymentError::Reported(unplanned.to_string())),
    }
}

fn edit(change: fn(Map<String, Value>) -> zirbana_lima::Change) -> Vec<Effect> {
    let settings = Map::from_iter([("cpus".to_owned(), json!(4))]);
    guest(false, Some(&change(settings)), &[], &[])
}

// --- [SUPPLIERS]

const OFFICE: &str = "203.0.113.0/24";

#[derive(Debug)]
struct Databases(Shelf);

#[async_trait]
impl Cloud for Databases {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        match request.uri().path() {
            "/" => reply(StatusCode::OK, "198.51.100.9\n"),
            "/v2/databases/options" => reply(
                StatusCode::OK,
                json!({
                    "options": { "pg": { "regions": ["nyc3"], "versions": ["18"], "layouts": [{ "num_nodes": 2, "sizes": ["db-s-2vcpu-4gb"] }] } },
                    "version_availability": { "pg": [] }
                })
                .to_string(),
            ),
            "/v2/catalog/product-groups/pg/skus" => {
                let attributes = [("cpu_type", "Shared"), ("vcpu", "2"), ("memory_gb", "4")].map(|(name, value)| json!({ "name": name, "value": value }));
                let price = json!({ "currency": "USD", "rate": "0.08", "unit": "ITEM_PER_HOUR" });
                reply(StatusCode::OK, json!({ "skus": [{ "sku": "1-DO-PG", "attributes": attributes, "prices": [price] }], "next_page_token": "" }).to_string())
            }
            path if request.method() == Method::GET && matches!(path.split('/').collect_tuple(), Some(("", "v2", "databases", id, "ca")) if !id.is_empty()) => reply(StatusCode::FORBIDDEN, "{}"),
            _ => self.0.answer(request).await,
        }
    }

    async fn reset(&self) -> Outcome { self.0.reset().await }
}

fn supplied(peer: impl Cloud + 'static, run: impl AsyncFnOnce(&Host, Environment) -> Outcome) -> Outcome {
    let home = TempDir::new_in("/tmp")?;
    let host = host(home.path())?;
    let environment = Environment { id: "environment:production".parse()?, .. };
    temp_env::with_vars(["DIGITALOCEAN_TOKEN", "HOSTINGER_API_TOKEN", "ZIRBANA_MACHINE_VPS_KEY"].map(|name| (name, Some("token"))), || online(peer, async |_| run(&host, environment).await))
}

fn declared(environment: Environment) -> Outcome<Document> {
    let document = Document { environments: vec![environment], ..Document::new(literal!(Name, "studio")) };
    Ok(document.compile()?.into_document())
}

async fn planned(host: &Host, environment: Environment) -> Outcome<Plan> {
    let target = Target::Named(environment.id.name().clone());
    let document = declared(environment)?;
    Ok(inspect(&Run::new("plan", host.started), &document, &target, &Apps::new(), host, false).await?)
}

fn vps_catalog(request: &Request<Bytes>) -> Option<Value> {
    let price = json!({ "id": "kvm-2-usd-1m", "currency": "USD", "price": 1099, "first_period_price": 1099, "period": 1, "period_unit": "month" });
    match request.uri().path() {
        "/api/billing/v1/catalog" => Some(json!([{ "id": "kvm-2", "name": "KVM 2", "category": "VPS", "prices": [price], "metadata": { "cpus": "2", "memory": "8192", "disk_space": "102400" } }])),
        "/api/vps/v1/data-centers" => Some(json!([{ "id": 9, "name": "phx", "location": "us", "city": "Phoenix", "continent": "North America" }])),
        "/api/vps/v1/virtual-machines" => Some(json!([])),
        _ => None,
    }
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

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REVIEW]

#[test]
fn a_named_plan_keeps_the_selected_app_and_the_other_consumers_it_affects() -> Outcome {
    let chosen = "app:shop".parse::<Address>()?;
    let plan = reviewed(chosen.clone(), Inventory::default())?;
    let affected = "app:blog".parse()?;
    assert_matches!(&plan.scope, report::Scope::Named { selection, .. }
        if (selection.role(&chosen), selection.role(&affected)) == (Some(Role::Included), Some(Role::Affected)));
    Ok(())
}

#[rstest]
#[case::unrelated("app:shop", false)]
#[case::selected("app:worker", true)]
fn a_missing_entry_blocks_only_the_plan_that_deploys_its_app(#[case] chosen: Address, #[case] partial: bool) -> Outcome {
    let plan = reviewed(chosen, Inventory::default())?;
    let worker = plan.applications.get(&literal!(Name, "worker")).ok_or("running worker")?;
    let web = worker.processes.get(&literal!(Name, "web")).ok_or("worker process")?;
    let missing = Subject::Declared("app:worker/process:web".parse()?);
    assert_matches!(&web.unavailable, Some(PlanError::Unconnected { subject, .. }) if subject.as_ref() == &missing);
    assert_eq!(plan.is_partial(), partial, "{plan}");
    Ok(())
}

#[test]
fn a_plan_reports_setting_sources_and_withholds_credentials() -> Outcome {
    let plan = reviewed("app:shop".parse()?, Inventory::default())?;
    let shop = plan.applications.get(&literal!(Name, "shop")).ok_or("shop")?;
    let source = |name| shop.settings.get(&name);
    assert_matches!(
        (source(literal!(VariableName, "ZIRBANA_BANNER")), source(literal!(VariableName, "ZIRBANA_TITLE")), source(literal!(VariableName, "ZIRBANA_PRIVATE"))),
        (Some(SettingSource::Environment), Some(SettingSource::Declaration), Some(SettingSource::Input(key))) if key == &literal!(VariableName, "ZIRBANA_APP_SHOP__PRIVATE")
    );
    assert_matches!(&plan.scope, report::Scope::Named { images, .. } if matches!(images.as_slice(), [image] if matches!(image.credential, Some(Credential::Identity(_)))));
    let pull = Effect::of(&plan::Change::Pull(signed()?));
    assert_matches!(pull.as_slice(), [_]);
    let disclosed = format!("{plan}{plan:?}{}{pull:?}", serde_json::to_string(&plan)?);
    let exposed = ["registry-reader", "pull-only-fixture", "value withheld"].map(|value| disclosed.contains(value));
    assert_eq!(exposed, [false; 3]);
    Ok(())
}

#[tokio::test]
async fn unscheduled_definition_failures_keep_their_source_positions() -> Outcome {
    let root = TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?;
    let host = host(root.path())?;
    let file = Language::TypeScript.file();
    fs_err::write(
        root.path().join(file),
        r#"import { backend, environment, machine, ssh, volume } from "zirbana";
const data = volume("data");
const logs = volume("logs");
const staging = environment("staging", machine("preview", ssh({ host: "203.0.113.7" })), volume("data"), volume("logs"));
export default backend("studio", staging, environment("production", machine("main", ssh({ host: "203.0.113.8" })), data, logs));
"#,
    )?;
    let definition = Definition::load(&Run::new("plan", host.started), &host).await?;
    let document = definition.document();
    let environment = document.environment(&literal!(Name, "production")).ok_or("production")?;
    let placement = solved(document, environment, observed(environment))?;
    let related = Box::new([Site::from(Subject::Declared("volume:logs".parse()?))]);
    let refusal = Refusal { related, ..Site::from(Subject::Declared("volume:data".parse()?)).refuse("insufficient space") };
    let mut inventory = Inventory::default();
    inventory.unscheduled = Some(DeploymentError::Refused { refusals: nev![refusal], environment: None });
    let plan = Plan::named(document, environment, &placement, &[], inventory);
    let error = definition.with_source(DeploymentError::PartialPlan(Box::new(plan)));
    let failure = Failure::from_error(&error, None, None);
    let [diagnostic] = failure.diagnostics.as_array::<1>().ok_or_else(|| format!("{failure:?}"))?;
    let primary = diagnostic.position.as_ref().ok_or("data volume declaration")?;
    let positions = iter::once(primary).chain(&diagnostic.related).map(|at| (Path::new(&at.file), at.line.get())).collect::<Vec<_>>();
    assert_eq!(positions, [(Path::new(file), 2), (Path::new(file), 3)], "{diagnostic:?}");
    Ok(())
}

#[test]
fn a_partial_plan_advises_the_recovery_of_the_failure_that_has_one() -> Outcome {
    let mut unread = Inventory::default();
    unread.failures.extend([DeploymentError::Reported("no answer".to_owned()), DeploymentError::IncompleteBackup]);
    let plan = reviewed("app:shop".parse()?, unread)?;
    assert_matches!(
        (plan.is_partial(), DeploymentError::PartialPlan(Box::new(plan)).advice()),
        (true, Some(SuggestedCall::BackupList { arguments, .. })) if arguments.environment == literal!(Name, "production")
    );
    Ok(())
}

// --- [DATABASE_ACCESS]

#[rstest]
#[case::empty(&[], Some(["198.51.100.9/32"].as_slice()))]
#[case::runner(&[OFFICE, "runner"], Some(["198.51.100.9/32", OFFICE].as_slice()))]
#[case::public(&[OFFICE, "0.0.0.0/0"], Some(["0.0.0.0/0"].as_slice()))]
#[case::unchanged(&[OFFICE], None)]
#[case::replaced(&["198.18.0.0/15"], Some(["198.18.0.0/15"].as_slice()))]
fn database_admission_distinguishes_declaration_edits_from_drift_after_denied_access(#[case] requested: &[&str], #[case] expected: Option<&[&str]>) -> Outcome {
    let instance = Instance { service: ResourceKind::Postgres, id: "instance:main".parse()?, major: NonZero::new(18), .. };
    let owner = Address::from(&instance.id);
    let address = owner.child(Segment::Runtime);
    let hosting = |admits: &[&str], environment: Environment| -> Outcome<Environment> {
        let admits = serde_path_to_error::deserialize::<_, Vec<Admission>>(json!(admits))?;
        let postgres = digitalocean::Postgres { region: "nyc3".parse()?, size: "db-s-2vcpu-4gb".parse()?, admits, .. };
        let database = Instance { hosted: Some(postgres.into()), ..instance.clone() };
        Ok(Environment { instances: vec![database], ..environment })
    };
    let before = [OFFICE];
    let peer = Databases(Shelf::digitalocean(|objects| objects.publish("databases", &json!({ "status": "online" }))));
    supplied(peer, async |host, environment| {
        let document = declared(hosting(&before, environment.clone())?)?;
        let proposal = Proposal::prepare(&Run::new("plan", host.started), &document, environment.id.name(), &Apps::new(), host).await?;
        let outcome = Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()))).await?.outcome;
        assert_matches!(outcome.failures.as_slice(), [DeploymentError::At { subject: Subject::Declared(failed), source: deref!(DeploymentError::Account(error)) }]
            if failed == &owner && error.status() == Some(StatusCode::FORBIDDEN));
        let plan = planned(host, hosting(requested, environment)?).await?;
        let graph = plan.changes.as_ref().ok_or("database plan")?;
        let server = graph.iter().find(|change| change.address == address).ok_or("database runtime")?;
        let drift = plan.drift.as_ref().ok_or("database observations")?;
        let field = "admits";
        let changes = drift.differences.iter().filter(|change| change.address == address).flat_map(|change| &change.fields).filter(|reading| reading.name == field);
        let ranges = |ranges: &[&str]| -> Outcome<Reading> {
            let sources = ranges.iter().map(|range| range.parse().map(Source::Network)).collect::<Result<BTreeSet<_>, _>>()?;
            Ok(Reading::Value(serde_json::to_value(sources)?))
        };
        let difference = expected
            .map(|accepted| -> Outcome<Field> {
                let recorded = ranges(&before)?;
                Ok(Field { name: field.to_owned(), declared: ranges(accepted)?, observed: recorded.clone(), recorded })
            })
            .transpose()?;
        assert_eq!(changes.cloned().collect_vec(), difference.as_slice(), "{plan}");
        assert_eq!((server.action, drift.is_drifted()), (expected.map_or(Action::Keep, |_| Action::Update), false), "{plan}");
        Ok(())
    })
}

// --- [ORDERS]

#[test]
fn what_a_supplier_does_not_report_holds_no_order_back() -> Outcome {
    let order = hostinger::Order { price: "kvm-2-usd-1m".parse()?, template: NonZero::<u64>::MIN, .. };
    let capacity = Capacity::Hostinger(hostinger::Vps { plan: "kvm-2".parse()?, data_center: NonZero::new(9), order: Some(order), .. });
    let vps = Machine { id: "machine:vps".parse()?, capacity, .. };
    supplied(Answers(vps_catalog), async |host, environment| {
        let address = Address::from(&vps.id);
        let plan = planned(host, Environment { machines: vec![vps], ..environment }).await?;
        let orders = plan.changes.iter().flat_map(|graph| graph.changes()).filter(|change| change.address == address).map(|change| change.action).collect::<Vec<_>>();
        assert_matches!((plan.is_partial(), orders.as_slice()), (false, [Action::Create]), "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::as_it_was_ordered("pd-standard", false)]
#[case::changed("pd-ssd", true)]
fn a_plan_refuses_another_kind_for_a_disk_that_exists(#[case] kind: &str, #[case] is_refused: bool) -> Outcome {
    let key = google_key("shop")?;
    let capacity = Capacity::Google(google::Compute { project: "shop".parse()?, zone: "us-east1-b".parse()?, machine_type: "e2-small".parse()?, .. });
    let web = Machine { id: "machine:web".parse()?, capacity, .. };
    let origin = Origin::Adopt(Adoption { id: "data".to_owned(), .. });
    let data = Disk { id: "disk:data".parse()?, on: web.id.clone(), origin, kind: Some(DiskKind { name: kind.parse()?, .. }), detached: true, .. };
    temp_env::with_var("GOOGLE_SERVICE_ACCOUNT_JSON", Some(key), || {
        supplied(Answers(disk), async |host, environment| {
            let disk = Address::from(&data.id);
            let plan = planned(host, Environment { machines: vec![web], disks: vec![data], ..environment }).await?;
            let inventory = plan.inventory().ok_or("disk inventory")?;
            assert_matches!(inventory.assets.as_slice(), [(address, Some(observed))] if address == &disk && matches!(observed.observed, AssetDetails::Disk(_)), "{plan}");
            let drift = plan.drift.as_ref().ok_or("disk observations")?;
            let kinds = drift.differences.iter().filter(|change| change.address == disk).flat_map(|change| &change.fields).filter(|field| field.name == "kind");
            let changed = is_refused.then(|| Field { name: "kind".to_owned(), declared: json!(kind).into(), recorded: Reading::Unknown, observed: json!("pd-standard").into() });
            assert_eq!(kinds.cloned().collect_vec(), changed.as_slice(), "{plan}");
            let refusals = inventory.failures.iter().filter_map(|failure| match failure {
                DeploymentError::At { subject: Subject::Declared(owner), source: deref!(DeploymentError::Resource { address, .. }) } if owner == &disk => Some(address.as_ref()),
                _ => None,
            });
            assert_eq!(refusals.collect::<Vec<_>>(), is_refused.then_some(&disk).as_slice(), "{plan}");
            Ok(())
        })
    })
}

#[test]
fn new_disks_are_priced_and_refused_when_their_combined_quota_is_exhausted() -> Outcome {
    let capacity = Capacity::Digitalocean(digitalocean::Droplet { size: "s-1vcpu-1gb".parse()?, region: Some("nyc3".parse()?), .. });
    let web = Machine { id: "machine:web".parse()?, capacity, .. };
    let disks = ["disk:data", "disk:logs"].into_iter().map(|id| Ok(Disk { id: id.parse()?, on: web.id.clone(), size: Some("10GiB".parse()?), detached: true, .. })).collect::<Outcome<Vec<_>>>()?;
    supplied(Answers(volumes), async |host, environment| {
        let plan = planned(host, Environment { machines: vec![web], disks, ..environment }).await?;
        let inventory = plan.inventory().ok_or("disk inventory")?;
        let prices = inventory.disks.iter().map(|(name, price)| (name.clone(), price.amount)).collect::<BTreeMap<_, _>>();
        let amount = "0.0015".parse()?;
        assert_eq!(prices, BTreeMap::from([(literal!(Name, "data"), amount), (literal!(Name, "logs"), amount)]));
        let Some(DeploymentError::Foreign(cause)) = &inventory.unscheduled else { return Err(plan.to_string().into()) };
        assert_matches!(cause.downcast_ref(), Some(PlanError::Conflicts(conflicts))
            if matches!(conflicts.iter().exactly_one(), Ok(PlacementConflict::Quota { remaining: 1, required: 2, .. })), "{plan}");
        Ok(())
    })
}

// --- [LOCAL]

#[rstest]
#[case::start(plan::Run::Start)]
#[case::probe(plan::Run::Probe)]
fn a_kept_container_reports_both_the_resource_update_and_the_run(#[case] operation: plan::Run) -> Outcome {
    let project = Project::new(Namespace::new("local"), "shop");
    let spec = ContainerSpec::service(&project, "search", signed()?, &[], ContainerCreateBody::default());
    let limits = Box::new(ContainerUpdateBody { memory: Some(512 << 20), ..ContainerUpdateBody::default() });
    let effects = |update, run| Effect::of(&plan::Change::Keep { id: spec.identity.clone(), spec: Box::new(spec.clone()), update, run });
    let updating = effects(Some(limits.clone()), None);
    let running = effects(None, Some(operation));
    let combined = effects(Some(limits), Some(operation));
    assert_matches!((updating.as_slice(), running.as_slice()), ([resource], [task]) if resource.action != task.action && combined.iter().eq([resource, task]));
    Ok(())
}

#[rstest]
#[case::start_of_a_stopped_guest(guest(false, Some(&zirbana_lima::Change::Start), &[], &[]), Reason::Stopped, Interruption::None)]
#[case::edit_of_a_stopped_guest(edit(zirbana_lima::Change::Edit), Reason::Declared(["cpus".to_owned()].into()), Interruption::None)]
#[case::edit_of_a_running_guest(edit(zirbana_lima::Change::Restart), Reason::Declared(["cpus".to_owned()].into()), Interruption::Service)]
#[case::removal_beside_smaller_changes(
    [
        plan::Change::CreateVolume(Box::<VolumeCreateRequest>::default()),
        plan::Change::Settle { name: "web".to_owned(), transactions: BTreeMap::from([("web-1".to_owned(), Handover::Complete)]) },
        plan::Change::Remove { resource: plan::Resource::Container("old".to_owned()), id: "old".to_owned() },
    ].iter().flat_map(Effect::of).collect(),
    Reason::Requested,
    Interruption::Service
)]
#[case::connections(
    vec![
        Effect { action: "pause", subject: "reads".to_owned(), interruption: Interruption::Queries, .. },
        Effect { action: "restart", subject: "pool".to_owned(), interruption: Interruption::Connections, .. },
    ],
    Reason::Requested,
    Interruption::Connections
)]
#[case::queries(
    vec![Effect { action: "pause", subject: "reads".to_owned(), interruption: Interruption::Queries, .. }, Effect { action: "create", subject: "index".to_owned(), .. }],
    Reason::Requested,
    Interruption::Queries
)]
fn a_change_interrupts_as_much_as_the_worst_of_its_effects(#[case] effects: Vec<Effect>, #[case] reason: Reason, #[case] interruption: Interruption) {
    let planned = stated(Change { address: "machine:local/runtime", action: Action::Check, reason: Reason::Standing, work: Value::Null, .. }, &effects);
    assert_eq!((planned.action, planned.reason, planned.interruption), (Action::Update, reason, interruption), "{effects:?}");
}

#[rstest]
#[case::alone(None)]
#[case::beside_unavailable_identity(Some(json!({ "id": "app:desk", "source": { "node": { "path": "apps/desk" } }, "resources": { "login": { "identity": {} } } })))]
fn an_offline_local_plan_keeps_the_independent_database_and_server(#[case] beside: Option<Value>) -> Outcome {
    let home = TempDir::new_in("/tmp")?;
    let host = host(home.path())?;
    let shop = json!({ "id": "app:shop", "source": { "node": { "path": "apps/shop" } }, "resources": { "db": { "postgres": {} } } });
    let blocked = beside.as_ref().map(|_| "instance:identity-app-desk-login".parse::<Address>()).transpose()?;
    let apps = iter::once(shop).chain(beside).collect::<Vec<_>>();
    let document = decode(&json!({ "schema": "<version>", "backend": "studio", "apps": apps }).to_string())?;
    let endpoint = format!("unix://{}", home.path().join("docker.sock").display());
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let plan = temp_env::with_vars([("DOCKER_CONTEXT", None), ("DOCKER_HOST", Some(endpoint))], || {
        runtime.block_on(inspect(&Run::new("plan", host.started), &document, &Target::Local, &Apps::new(), &host, false))
    })?;
    let graph = plan.changes.as_ref().ok_or("local changes")?;
    let commands =
        ["app:shop/database:db".parse::<Address>()?, "instance:main-app-shop-db/runtime".parse()?].map(|address| graph.iter().find(|change| change.address == address).map(|change| change.action));
    let report::Scope::Local { observed: None, failures, .. } = &plan.scope else { return Err(plan.to_string().into()) };
    let refused = failures.iter().filter_map(|failure| match failure {
        DeploymentError::At { subject: Subject::Declared(owner), source: deref!(DeploymentError::Refused { .. }) } => Some(owner),
        _ => None,
    });
    assert_eq!(refused.collect::<Vec<_>>(), blocked.iter().collect::<Vec<_>>(), "{plan}");
    assert_eq!((commands, plan.is_partial()), ([Some(Action::Create); 2], blocked.is_some()), "{plan}");
    Ok(())
}

// --- [SELECTION]

#[property_test(config = ProptestConfig::with_cases(8))]
fn a_plan_for_one_app_changes_all_it_includes_and_no_other_record(#[strategy = backends()] backend: Backend, standing: [bool; 4], chosen: Index) {
    let chosen = chosen.get(&backend.document.apps).id.clone();
    let standing = backend.document.apps.iter().zip(standing).filter(|(_, stands)| *stands).map(|(app, _)| app.id.clone()).collect::<Apps>();
    let planning = async {
        let home = TempDir::new_in("/tmp")?;
        let host = host(home.path())?;
        let socket = home.path().join("incus.sock");
        let cpus = NonZero::new(16);
        let memory = "64GiB".parse::<Size>()?;
        let supply = json!({ "cpu": { "architecture": "x86_64", "total": cpus }, "memory": { "total": memory.0, "used": 0 }, "resources": {} });
        let answering = Router::new().fallback(Json(json!({ "type": "sync", "metadata": supply })));
        let _peer = AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(&socket)?, answering).into_future()));
        let unallocated = Capacity::Incus(incus::Machine {
            endpoint: incus::Endpoint::Unix(socket.to_str().ok_or_else(|| io::Error::other(format!("Incus needs a UTF-8 socket path, got {socket:?}")))?.parse()?),
            project: backend.document.backend.as_ref().parse()?,
            cpus,
            memory: Some(memory),
            launch: Some(incus::Launch { image: "debian/13".parse()?, .. }),
            ..
        });
        let environment = backend.environment;
        let machines = environment.machines.into_iter().map(|machine| Machine {
            capacity: unallocated.clone(),
            connection: Connection { identity: Some(Identity::Agent { key: None, socket: None }), ..machine.connection },
            ..machine
        });
        let isolated = Environment { machines: machines.collect(), zone: None, ingress: None, routes: Vec::new(), containers: Vec::new(), daemons: Vec::new(), ..environment };
        let document = Document { hosted: Vec::new(), environments: vec![isolated], ..backend.document };
        if !standing.is_empty() {
            let Some((before, _)) = placed(&host, &document, &standing).await? else { return Ok(None) };
            let store = ClaimStore::new(Files::new(EngineHome::User(home.path()).path(Location::Directory(Directory::Store))), &document.backend, None);
            let claim = store.open(&literal!(Name, "production"), Scope::everything(), &holder("operator")).await?;
            let updated = claim
                .update(|state| {
                    before.changes().filter(|change| change.recorded).try_for_each(|change| {
                        let record = state.records.entry(change.address.clone()).or_default();
                        record.intend(&change.address, change.action, change.work.clone(), Value::Null, None)?;
                        record.complete(Outputs::default());
                        Ok::<_, DeploymentError>(())
                    })
                })
                .await;
            updated.and(claim.release().await.map_err(DeploymentError::from))?;
        }
        placed(&host, &document, &[chosen.clone()].into()).await
    };
    let planned = Builder::new_current_thread().enable_all().build()?.block_on(planning)?;
    let (changes, selection) = planned.ok_or_else(|| TestCaseError::reject("apps that call each other stand on separate machines"))?;

    let included = selection.0.iter().filter_map(|(address, member)| (member.role == Role::Included).then_some(address));
    let outside = changes.changes().map(|change| &change.address).find(|address| !matches!(address.root(), Segment::Machine(_)) && !included.clone().any(|owner| owner.contains(address)));
    let left_out = included.filter(|address| address.kind() != Kind::Daemon).find(|wanted| !changes.iter().any(|change| wanted.contains(&change.address)));
    prop_assert_eq!((selection.role(&Address::from(&chosen)), outside, left_out), (Some(Role::Included), None, None), "plan for {} where {:?} stand", chosen, standing);
}
