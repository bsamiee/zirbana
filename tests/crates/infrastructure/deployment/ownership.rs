use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::Timestamp;
use proptest::{prop_assert_ne, property_test};
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::errors::Subject;
use zirbana::literal;
use zirbana::names::{Domain, Name};
use zirbana::project::Project;
use zirbana::reference::{Address, Segment};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::Proposal;
use zirbana_deployment::plan::inventory::Stays;
use zirbana_deployment::plan::report::Plan;
use zirbana_deployment::retirement::report::{Settlement, Target};
use zirbana_deployment::retirement::{Applied, Selection, plan};
use zirbana_deployment::state::record::{MountPoint, Replica, Retained};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Outcome, Record, Request};
use zirbana_state::{Files, Scope};

use crate::environments::{Checkout, holder, host};

// --- [VALUES] --------------------------------------------------------------------------

const BUCKET: &str = "app:shop/bucket:media";

const DATABASE: &str = "app:shop/database:db";

const SERVER: &str = "instance:store";

const ZONE: &str = "zone:example.com";

// --- [FIXTURES] ------------------------------------------------------------------------

struct Studio {
    _home: TempDir,
    host: Host,
    environment: Name,
    store: ClaimStore,
}

impl Studio {
    async fn holding(change: impl FnOnce(&mut Snapshot) -> Result<(), Box<dyn Error>>) -> Result<Self, Box<dyn Error>> {
        let (home, environment) = (tempfile::tempdir()?, literal!(Name, "production"));
        let host = host(home.path())?;
        let store = ClaimStore::new(Files::new(EngineHome::User(&host.home).path(Location::Store)), &literal!(Name, "tools"), None);
        let claim = store.open(&environment, Scope::everything(), &holder()).await?;
        claim.update(change).await?;
        claim.release().await?;
        Ok(Self { _home: home, host, environment, store })
    }

    fn run(&self, command: &'static str) -> Run { Run::new(command, self.host.started) }

    async fn destroy(&self, project: &Project, data: &[&str]) -> Result<Applied, DeploymentError> {
        let selection = Selection::Obsolete { data: data.iter().map(|&named| named.to_owned()).collect() };
        let planned = Box::pin(plan(&self.run("destroy"), project.document(), &self.environment, &self.host, selection)).await?;
        Box::pin(planned.apply(&self.run("destroy"), project.document(), &self.host)).await
    }

    async fn apply(&self, project: &Project) -> Result<Plan, DeploymentError> {
        let proposal = Proposal::prepare(&self.run("plan"), project.document(), &self.environment, &BTreeSet::new(), &self.host).await?;
        Ok(Box::pin(proposal.apply(&self.run("apply"))).await?.plan)
    }

    async fn state(&self) -> Result<Snapshot, Box<dyn Error>> { Ok(self.store.read(&self.environment).await?) }
}

fn declaring(apps: &Value, environment: Value) -> Result<Project, Box<dyn Error>> {
    let environment = [json!({ "id": "environment:production" }), environment].into_iter().filter_map(|part| part.as_object().cloned()).flatten().collect::<Value>();
    Ok(Project::from_json(json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": "tools", "apps": apps, "environments": [environment] }).to_string().as_bytes())?)
}

fn shop(resources: &Value) -> Value {
    let image = format!("127.0.0.1:1/shop@sha256:{}", "0".repeat(64));
    json!([{ "id": "app:shop", "source": { "image": { "reference": image } }, "resources": resources, "processes": { "serve": {} } }])
}

fn on(machine: &str) -> Value { json!({ "machines": [{ "id": format!("machine:{machine}"), "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } }] }) }

fn record(state: &mut Snapshot, address: &str, protected: bool, (work, outputs): (Value, &[(&str, Value)])) -> Result<(), Box<dyn Error>> {
    let (id, at) = (Uuid::new_v4(), Timestamp::now());
    let outputs = Outputs { values: outputs.iter().map(|(name, value)| ((*name).to_owned(), value.clone())).collect(), ..Outputs::default() };
    let outcome = Some(Outcome { at, result: Ok(outputs) });
    let current = Request { id, at, action: Action::Create, work, inputs: Outputs::default(), protected, basis: None, outcome, .. };
    state.records.insert(address.parse()?, Record { current: Some(current), .. });
    Ok(())
}

fn object(id: &str, owner: Option<Uuid>) -> Value { json!({ "identity": { "id": id, "immutable": id }, "owner": owner }) }

fn volume_on(state: &mut Snapshot, machine: &str, owner: &str) -> Result<(), Box<dyn Error>> {
    let replica = Replica { owner: owner.parse()?, machine: Some(machine.parse()?), number: None };
    state.volumes.0.insert(MountPoint { replica, path: "/data".to_owned() }, Retained { volume: "store".to_owned(), created: None, .. });
    Ok(())
}

fn data_on(state: &mut Snapshot, machine: &str, (address, protected): (&str, Option<&str>)) -> Result<(), Box<dyn Error>> {
    let (category, engine) = if address == BUCKET { ("bucket", "seaweedfs") } else { ("postgres", "postgres") };
    let held = json!({ "store": {
        "secrets": {}, "ports": {}, "shares": {}, "system_identifier": 7,
        "ownership": { "category": category, "engine": engine, "declared": protected.filter(|held| *held == SERVER), "shares": { "shop": address } },
    } });
    state.services = serde_path_to_error::deserialize(json!({ "instances": held }))?;
    volume_on(state, machine, SERVER)?;
    state.hosts.insert(machine.parse()?, "ssh-ed25519 AAAA".to_owned());
    record(state, address, protected == Some(address), (json!({ "name": "shop" }), &[]))?;
    record(state, &format!("{SERVER}/runtime"), protected == Some(SERVER), (Value::Null, &[]))
}

fn pinned(service: &str, name: &str, owners: &[&str]) -> Value {
    let archive = json!({
        "subject": { "service": service, "name": name }, "id": Uuid::from_u128(7), "captured": "2026-12-24T14:05:00Z", "expiry": "scheduled",
        "bytes": 1024, "sha256": "0".repeat(64), "hold": null, "description": {}
    });
    json!({ "archive": archive, "owners": owners })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHECKOUTS]

#[property_test]
fn checkout_paths_with_the_same_folder_name_get_distinct_dns_names(#[strategy = "[a-zA-Z0-9_. \u{645}-]{1,80}"] folder: String) {
    let backend = literal!(Name, "tools");
    let [first, second] = ["/one/work", "/two/work"].map(|parent| Domain::try_new(checkout(&backend, &Path::new(parent).join(&folder)).container_name("web")));
    prop_assert_ne!(first?, second?);
}

// --- [ROUTES]

#[rstest]
#[case::implied(json!([]))]
#[case::stated(json!([
    { "target": "app:shop/process:serve" },
    { "target": "container:search", "zone": { "cloudflare.zone": { "id": "zone:example.net", "credential": "SEARCH" } } }
]))]
#[tokio::test]
async fn a_selected_app_requires_credentials_only_for_the_zone_it_publishes_in(#[case] routes: Value) -> Result<(), Box<dyn Error>> {
    let apps = json!([{ "id": "app:shop", "source": { "node": { "path": "./shop" } }, "processes": { "serve": { "port": 8080 } } }]);
    let environment = json!({
        "machines": on("web").get("machines"), "ingress": { "machine": "machine:web" },
        "secrets": { "suppliers": { "sealedFile": { "file": "supplier.age", "identity": { "file": "absent.identity" } } } },
        "zone": { "cloudflare.zone": { "id": ZONE, "credential": "SHOP" } }, "routes": routes,
        "containers": [{ "id": "container:search", "image": "127.0.0.1:1/search", "port": 7700 }]
    });
    let trial = Checkout::of(declaring(&apps, environment)?.into_document())?;
    let run = Run::new("plan", trial.host.started);
    let selected = BTreeSet::from(["app:shop".parse()?]);
    let proposal = Box::pin(Proposal::prepare(&run, &trial.document, &trial.environment, &selected, &trial.host)).await?;
    let inventory = proposal.report().inventory().ok_or("missing zone inventory")?;
    let zones = inventory.missing.iter().filter_map(|missing| match &missing.refusal.at.subject {
        Subject::Declared(address) if matches!(address.root(), Segment::Zone(_)) => Some(address),
        _ => None,
    });
    assert_eq!(zones.collect::<Vec<_>>(), [&ZONE.parse::<Address>()?]);
    Ok(())
}

// --- [RETENTION]

#[rstest]
#[case::with_adopt_left_out(json!({}))]
#[case::under_existing(json!({ "existing": "example.com" }))]
#[tokio::test]
async fn a_zone_the_environment_uses_is_never_offered_for_deletion(#[case] origin: Value) -> Result<(), Box<dyn Error>> {
    let studio = Studio::holding(|state| {
        let adopted = [("object", object("example.com", Some(Uuid::new_v4()))), ("origin", json!({ "adopt": "example.com" }))];
        record(state, ZONE, false, (json!({ "digitalocean.zone": { "id": ZONE, "adopt": "example.com" } }), &adopted))
    });
    let studio = studio.await?;
    let zone = [json!({ "id": ZONE }), origin].into_iter().filter_map(|part| part.as_object().cloned()).flatten().collect::<Value>();
    let project = declaring(&json!([]), json!({ "zone": { "digitalocean.zone": zone } }))?;
    let named = studio.destroy(&project, &[ZONE]).await;
    assert!(matches!(&named, Err(DeploymentError::Destination { name, .. }) if name == ZONE), "{named:?}");
    let planned = studio.apply(&project).await?;
    assert_eq!(planned.inventory().map(|inventory| &inventory.undeclared), Some(&BTreeMap::new()));
    Ok(())
}

#[tokio::test]
async fn a_public_route_left_out_stays_recorded_and_each_plan_names_it() -> Result<(), Box<dyn Error>> {
    const ROUTE: &str = "route:shop.example.com";
    let studio = Studio::holding(|state| record(state, ROUTE, false, (json!({ "zone": ZONE }), &[]))).await?;
    let project = declaring(&json!([]), json!({}))?;
    let route = ROUTE.parse::<Address>()?;
    let retained = BTreeMap::from([(route.clone(), Stays::Undeclared)]);
    for attempt in ["first", "second"] {
        let planned = studio.apply(&project).await?;
        assert_eq!((studio.state().await?.record(&route).is_some(), planned.inventory().map(|inventory| &inventory.undeclared)), (true, Some(&retained)), "{attempt} apply");
    }
    Ok(())
}

#[tokio::test]
async fn a_complete_apply_forgets_each_machine_it_no_longer_uses_unless_it_holds_data_or_was_made_here() -> Result<(), Box<dyn Error>> {
    let studio = Studio::holding(|state| {
        data_on(state, "store", (DATABASE, None))?;
        for name in ["old", "read", "made"] {
            state.hosts.insert(name.parse()?, "ssh-ed25519 AAAA".to_owned());
        }
        record(state, "machine:read", false, (Value::Null, &[("object", object("1", None)), ("origin", json!({ "existing": "1" }))]))?;
        record(state, "machine:made", false, (Value::Null, &[("object", object("2", Some(Uuid::new_v4()))), ("origin", json!({}))]))
    });
    let (studio, project) = (studio.await?, declaring(&json!([]), json!({}))?);
    let planned = studio.apply(&project).await?;
    let state = studio.state().await?;
    let left = (state.hosts.keys().map(AsRef::as_ref).collect::<Vec<&str>>(), state.record(&"machine:read".parse()?).is_some(), state.record(&"machine:made".parse()?).is_some());
    assert_eq!(left, (vec!["made", "store"], false, true), "{planned}");
    let undeclared = &planned.inventory().ok_or("missing machine inventory")?.undeclared;
    assert_eq!((undeclared.get(&"machine:old".parse()?), undeclared.get(&"machine:read".parse()?)), (Some(&Stays::Read), Some(&Stays::Read)));
    Ok(())
}

#[tokio::test]
async fn a_server_of_the_team_that_left_the_definition_stays_recorded_until_it_answers_or_is_forgotten_by_name() -> Result<(), Box<dyn Error>> {
    let (former, project) = (declaring(&json!([]), on("old"))?, declaring(&json!([]), json!({}))?);
    let studio = Studio::holding(|state| {
        state.declared = former.document().environments.first().cloned().map(Box::new);
        state.hosts.insert(literal!(Name, "old"), "ssh-ed25519 AAAA".to_owned());
        volume_on(state, "old", "container:store")?;
        volume_on(state, "old", "app:shop/process:serve")
    });
    let studio = studio.await?;
    let planned = studio.apply(&project).await?;
    assert_eq!(planned.inventory().map(|inventory| &inventory.undeclared), Some(&BTreeMap::from([("machine:old".parse()?, Stays::Former)])));
    for (named, is_partial, left) in [(&[][..], true, 1), (&["machine:old"], false, 0)] {
        let applied = studio.destroy(&project, named).await?;
        let state = studio.state().await?;
        assert_eq!((applied.is_partial(), state.hosts.len(), state.volumes.0.len()), (is_partial, left, 2 * left), "after {named:?} was named: {applied}");
    }
    Ok(())
}

#[rstest]
#[case::a_database(DATABASE, DATABASE, |protect| (json!({ "db": { "postgres": { "protect": protect } } }), json!([])))]
#[case::a_bucket_of_one_app(BUCKET, BUCKET, |protect| (json!({ "media": { "bucket": { "protect": protect } } }), json!([])))]
#[case::a_database_of_a_protected_server(DATABASE, SERVER, |protect| (
    json!({ "db": { "postgres": {} } }),
    json!([{ "service": "postgres", "id": SERVER, "serves": ["app:shop"], "protect": protect }])
))]
#[tokio::test]
async fn data_on_a_machine_that_is_gone_is_given_up_by_name_once_nothing_protects_it(
    #[case] data: &str,
    #[case] protected: &str,
    #[case] requested: fn(bool) -> (Value, Value),
) -> Result<(), Box<dyn Error>> {
    let studio = Studio::holding(|state| data_on(state, "old", (data, Some(protected)))).await?;
    let stated = |protect: bool, machine: &str| {
        let (resources, instances) = requested(protect);
        declaring(&shop(&resources), json!({ "machines": on(machine).get("machines"), "instances": instances }))
    };
    let released = stated(false, "new")?;
    let refusing = [
        ("protected", stated(true, "new")?),
        ("left out of its app", declaring(&shop(&json!({})), on("new"))?),
        ("left out with its app", declaring(&json!([]), on("new"))?),
        ("on its machine", stated(false, "old")?),
    ];
    for (reason, project) in &refusing {
        let kept = studio.destroy(project, &[data]).await;
        assert!(matches!(&kept, Err(DeploymentError::Destination { name, .. }) if name == data), "recorded as protected and {reason}: {kept:?}");
    }
    let unnamed = studio.destroy(&released, &[]).await?;
    assert_eq!(studio.state().await?.volumes.0.len(), 1, "data nobody named stays: {unnamed}");
    let applied = studio.destroy(&released, &[data]).await?;
    let target = Target::Resource(data.parse()?);
    assert!(applied.outcomes.iter().any(|outcome| outcome.target == target && outcome.settlement == Settlement::Forgotten), "{applied}");
    let state = studio.state().await?;
    assert_eq!((state.volumes.0.len(), state.services.is_empty(), state.record(&data.parse()?).is_some_and(|held| held.current.is_some())), (0, true, false), "{applied}");
    Ok(())
}

#[rstest]
#[case::a_database(DATABASE, json!({ "database": { "instance": "store", "name": "shop" } }), pinned("store", "shop", &[DATABASE]))]
#[case::a_bucket(BUCKET, json!({ "bucket": { "owner": BUCKET, "instance": "store", "name": "shop", "writable": true } }), pinned(BUCKET, "bucket", &[BUCKET]))]
#[tokio::test]
async fn data_of_a_lost_machine_stays_recorded_until_it_is_restored(#[case] data: &str, #[case] held: Value, #[case] archive: Value) -> Result<(), Box<dyn Error>> {
    let studio = Studio::holding(|state| {
        data_on(state, "old", (data, None))?;
        let lost = json!({ "previous": object("1", None), "store": null, "data": [[held, archive]] });
        record(state, "backup/machine:old", false, (lost, &[]))
    });
    let (studio, project) = (studio.await?, declaring(&json!([]), on("new"))?);
    let refused = studio.destroy(&project, &[data]).await;
    let state = studio.state().await?;
    let is_recorded = state.record(&data.parse()?).is_some_and(|held| held.current.is_some());
    assert_eq!((state.volumes.0.len(), is_recorded), (1, true), "its archive waits to be restored: {refused:?}");
    assert!(matches!(&refused, Err(DeploymentError::Destination { name, .. }) if name == data), "{refused:?}");
    Ok(())
}
