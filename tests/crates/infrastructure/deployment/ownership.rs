use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::Timestamp;
use proptest::{prop_assert_ne, property_test};
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::Project;
use zirbana::errors::{InvalidValue, Subject};
use zirbana::literal;
use zirbana::names::{Domain, Name};
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Adoption, ComputeTarget, Id, Kind, Origin, Segment};
use zirbana::resource::postgres::Limits;
use zirbana_accounts::{Identity, ObjectReference, Resource};
use zirbana_accounts_tests::{Shelf, connected};
use zirbana_compute::machines::Machine;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{self, EngineHome};
use zirbana_deployment::host::{DefinitionSource, Host, Run};
use zirbana_deployment::plan::inventory::Stays;
use zirbana_deployment::plan::report::Plan;
use zirbana_deployment::plan::{Intended, Proposal};
use zirbana_deployment::requests::invoke;
use zirbana_deployment::requests::machines::Replace;
use zirbana_deployment::retirement::report::{Settlement, Target};
use zirbana_deployment::retirement::{Applied, Selection, plan};
use zirbana_deployment::state::availability::Condition;
use zirbana_deployment::state::record::{Location, Member};
use zirbana_deployment::state::release::Replica;
use zirbana_deployment::state::replication::Replication;
use zirbana_deployment::state::volumes::{AnonymousVolume, MountPoint, Mounts, NamedStorage, NamedVolume, Volumes};
use zirbana_deployment::state::work::databases::{Database, Share, ShareSettings};
use zirbana_deployment::state::work::machines::MachineOrder;
use zirbana_deployment::state::work::routes::Announcement;
use zirbana_deployment::state::work::{self, Supplied, Work};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_dns::zones::Zone;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Outcome, Record, Request};
use zirbana_state::{Files, Scope, StateFailure};
use zirbana_terminal::capture::Capture;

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
        let store = ClaimStore::new(Files::new(EngineHome::User(&host.home).path(paths::Location::Store)), &literal!(Name, "tools"), None);
        let claim = store.open(&environment, Scope::everything(), &holder()).await?;
        claim.update(change).await?;
        claim.release().await?;
        Ok(Self { _home: home, host, environment, store })
    }

    fn run(&self, command: &'static str) -> Run { Run::new(command, self.host.started) }

    async fn destroy(&self, project: &Project, data: impl IntoIterator<Item = Address>) -> Result<Applied, DeploymentError> {
        let selection = Selection::Obsolete { data: data.into_iter().collect() };
        let planned = Box::pin(plan(&self.run("destroy"), project.document(), &self.environment, &self.host, selection)).await?;
        Box::pin(planned.apply(&self.run("destroy"), project.document(), &self.host)).await
    }

    async fn apply(&self, project: &Project) -> Result<Plan, DeploymentError> {
        let intended = Intended::read(&self.run("plan"), project.document(), &self.environment, &self.host).await?;
        let proposal = Proposal::prepare(&self.run("plan"), &intended, &BTreeSet::new(), &self.host).await?;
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

fn record(state: &mut Snapshot, address: &str, protected: bool, (work, outputs): (Work, work::Outputs)) -> Result<(), Box<dyn Error>> {
    let (id, at) = (Uuid::new_v4(), Timestamp::now());
    let outcome = Some(Outcome { at, result: Ok(Outputs::new(outputs)) });
    let current = Request { id, at, action: Action::Create, work, protected, basis: None, outcome, .. };
    state.records.insert(address.parse()?, Record { current: Some(current), .. });
    Ok(())
}

fn supplied<T: Resource>(id: &str, owner: Option<Uuid>, origin: Origin) -> Supplied {
    Supplied { object: ObjectReference::new::<T>(Identity { id: id.to_owned(), immutable: id.to_owned() }, owner), origin, details: () }
}

fn share(name: &str, origin: Origin) -> Work { Share { name: name.to_owned(), origin, settings: ShareSettings::Prefix }.into() }

fn database(name: &str) -> Work {
    Database {
        name: name.to_owned(),
        origin: Origin::Create,
        extensions: BTreeSet::new(),
        settings: BTreeMap::new(),
        limits: Limits { .. },
        structure: None,
        schema: None,
        replicas: 0,
        messages: BTreeSet::new(),
    }
    .into()
}

fn volume_on(state: &mut Snapshot, machine: &str, owner: &str) -> Result<(), Box<dyn Error>> {
    let replica = Replica { owner: owner.parse()?, target: Some(ComputeTarget::Machine(Id::parse_name(machine)?)), number: None };
    state.volumes.anonymous.insert(MountPoint { replica, path: "/data".to_owned() }, AnonymousVolume { volume: owner.replace([':', '/'], "."), created: None });
    Ok(())
}

fn volume_in(state: &mut Snapshot, owner: &str, volume: &str, storage: NamedStorage) -> Result<(), Box<dyn Error>> {
    state.volumes.named.insert(owner.parse()?, NamedVolume { volume: volume.to_owned(), archive: None, storage });
    Ok(())
}

fn shared_with(machines: &[&str]) -> Result<NamedStorage, InvalidValue> {
    let targets = machines.iter().map(|machine| Id::parse_name(machine).map(ComputeTarget::Machine)).collect::<Result<_, _>>()?;
    Ok(NamedStorage::Shared { filesystem: Id::parse_name("media")?, directory: Uuid::from_u128(1), mounts: Mounts::Several { folder: Uuid::from_u128(2), targets } })
}

fn data_on(state: &mut Snapshot, machine: &str, (address, protected): (&str, Option<&str>)) -> Result<(), Box<dyn Error>> {
    let cluster = json!({ "postgres": { "installation": { "spatial": false }, "system": 7 } });
    let (category, engine) = if address == BUCKET { ("bucket", json!({ "object-storage": "seaweedfs" })) } else { ("postgres", cluster) };
    let held = json!({ "store": {
        "secrets": {}, "members": { format!("machine:{machine}"): { "ports": {} } }, "shares": {},
        "ownership": { "category": category, "engine": engine, "declared": protected.filter(|held| *held == SERVER), "shares": { "shop": address } },
    } });
    state.services = serde_path_to_error::deserialize(json!({ "instances": held }))?;
    if address != BUCKET {
        state.writers.insert(SERVER.parse()?, Replication::new(Id::parse_name(machine)?, "7-1-0/1000000".parse()?));
    }
    volume_on(state, machine, SERVER)?;
    state.hosts.insert(format!("machine:{machine}").parse()?, "ssh-ed25519 AAAA".to_owned());
    let work = if address == BUCKET { share("shop", Origin::Create) } else { database("shop") };
    record(state, address, protected == Some(address), (work, work::Outputs::None))?;
    record(state, &format!("{SERVER}/runtime"), protected == Some(SERVER), (Work::None, work::Outputs::None))
}

fn joined_by(state: &mut Snapshot, machines: &[&str]) -> Result<(), Box<dyn Error>> {
    let server = state.services.instances.values_mut().next().ok_or("no server is recorded")?;
    let members = machines.iter().map(|machine| Ok((Location::Machine(Id::parse_name(machine)?), Member { slot: Some((*machine).to_owned()), ..Member::default() })));
    server.members.extend(members.collect::<Result<BTreeMap<_, _>, InvalidValue>>()?);
    Ok(())
}

fn members(state: Snapshot) -> BTreeMap<String, Option<String>> {
    state.services.instances.into_values().flat_map(|server| server.members).map(|(location, member)| (location.to_string(), member.slot)).collect()
}

fn pinned(service: &str, name: &str, owners: &[&str]) -> Value {
    let archive = json!({
        "subject": { "service": service, "name": name }, "id": Uuid::from_u128(7), "captured": "2026-12-24T14:05:00Z", "expiry": "scheduled",
        "bytes": 1024, "sha256": "0".repeat(64), "hold": null, "description": {}
    });
    json!({ "reservation": Uuid::from_u128(8), "store": { "aws.s3": { "bucket": "archives", "region": "eu-west-1" } }, "source": { "archive": archive }, "owners": owners })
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
        "machines": on("web").get("machines"), "ingress": { "entrances": "machine:web" },
        "secrets": { "suppliers": { "sealedFile": { "file": "supplier.age", "identity": { "file": "absent.identity" } } } },
        "zone": { "cloudflare.zone": { "id": ZONE, "credential": "SHOP" } }, "routes": routes,
        "containers": [{ "id": "container:search", "image": "127.0.0.1:1/search", "port": 7700 }]
    });
    let trial = Checkout::of(declaring(&apps, environment)?.into_document())?;
    let run = Run::new("plan", trial.host.started);
    let selected = BTreeSet::from(["app:shop".parse()?]);
    let intended = Intended::read(&run, &trial.document, &trial.environment, &trial.host).await?;
    let proposal = Box::pin(Proposal::prepare(&run, &intended, &selected, &trial.host)).await?;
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
        let adopted = Origin::Adopt(Adoption { id: "example.com".to_owned(), .. });
        let zone = serde_path_to_error::deserialize::<_, DnsZone>(json!({ "digitalocean.zone": { "id": ZONE, "adopt": "example.com" } }))?;
        record(state, ZONE, false, (zone.into(), work::Outputs::Zone(supplied::<Zone>("example.com", Some(Uuid::new_v4()), adopted))))
    });
    let studio = studio.await?;
    let zone = [json!({ "id": ZONE }), origin].into_iter().filter_map(|part| part.as_object().cloned()).flatten().collect::<Value>();
    let project = declaring(&json!([]), json!({ "zone": { "digitalocean.zone": zone } }))?;
    let named = studio.destroy(&project, [ZONE.parse()?]).await;
    assert!(matches!(&named, Err(DeploymentError::Destination { name, .. }) if name == ZONE), "{named:?}");
    let planned = studio.apply(&project).await?;
    assert_eq!(planned.inventory().map(|inventory| &inventory.undeclared), Some(&BTreeMap::new()));
    Ok(())
}

#[tokio::test]
async fn a_public_route_nobody_answers_is_named_once_and_forgotten() -> Result<(), Box<dyn Error>> {
    const ROUTE: &str = "route:shop.example.com";
    let studio = Studio::holding(|state| record(state, ROUTE, false, (Announcement { zone: ZONE.parse()?, destination: None }.into(), work::Outputs::None))).await?;
    let project = declaring(&json!([]), json!({}))?;
    let route = ROUTE.parse::<Address>()?;
    for (attempt, named) in [("first", BTreeMap::from([(route.clone(), Stays::Read)])), ("second", BTreeMap::new())] {
        let planned = studio.apply(&project).await?;
        assert_eq!((studio.state().await?.record(&route).is_some(), planned.inventory().map(|inventory| &inventory.undeclared)), (false, Some(&named)), "{attempt} apply");
    }
    Ok(())
}

#[tokio::test]
async fn a_complete_apply_forgets_each_machine_it_no_longer_uses_unless_it_holds_data_or_was_made_here() -> Result<(), Box<dyn Error>> {
    let studio = Studio::holding(|state| {
        data_on(state, "store", (DATABASE, None))?;
        for name in ["old", "read", "made"] {
            state.hosts.insert(format!("machine:{name}").parse()?, "ssh-ed25519 AAAA".to_owned());
        }
        record(state, "machine:read", false, (Work::None, work::Outputs::Machine(supplied::<Machine>("1", None, Origin::Existing("1".to_owned())))))?;
        record(state, "machine:made", false, (Work::None, work::Outputs::Machine(supplied::<Machine>("2", Some(Uuid::new_v4()), Origin::Create))))
    });
    let (studio, project) = (studio.await?, declaring(&json!([]), json!({}))?);
    let planned = studio.apply(&project).await?;
    let state = studio.state().await?;
    let left = (state.hosts.keys().map(|machine| machine.name().as_ref()).collect::<Vec<&str>>(), state.record(&"machine:read".parse()?).is_some(), state.record(&"machine:made".parse()?).is_some());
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
        state.hosts.insert("machine:old".parse()?, "ssh-ed25519 AAAA".to_owned());
        volume_on(state, "old", "container:store")?;
        volume_on(state, "old", "app:shop/process:serve")
    });
    let studio = studio.await?;
    let planned = studio.apply(&project).await?;
    assert_eq!(planned.inventory().map(|inventory| &inventory.undeclared), Some(&BTreeMap::from([("machine:old".parse()?, Stays::Former)])));
    for (named, is_partial, left) in [(None, true, 1), (Some("machine:old".parse::<Address>()?), false, 0)] {
        let applied = studio.destroy(&project, named.clone()).await?;
        let state = studio.state().await?;
        assert_eq!((applied.is_partial(), state.hosts.len(), state.volumes.anonymous.len()), (is_partial, left, 2 * left), "after {named:?} was named: {applied}");
    }
    Ok(())
}

#[tokio::test]
async fn a_machine_that_leaves_neither_keeps_nor_takes_along_a_volume_it_shares() -> Result<(), Box<dyn Error>> {
    let (former, project) = (declaring(&json!([]), on("old"))?, declaring(&json!([]), json!({}))?);
    let studio = Studio::holding(|state| {
        state.declared = former.document().environments.first().cloned().map(Box::new);
        state.hosts.insert("machine:old".parse()?, "ssh-ed25519 AAAA".to_owned());
        volume_in(state, "volume:videos", "videos", shared_with(&["old", "web"])?)
    });
    let studio = studio.await?;
    let applied = studio.destroy(&project, ["machine:old".parse()?]).await?;
    let state = studio.state().await?;
    let storage = state.volumes.named.into_values().map(|volume| volume.storage).collect::<Vec<_>>();
    assert_eq!((state.hosts.len(), storage), (0, vec![shared_with(&["web"])?]), "{applied}");
    Ok(())
}

#[tokio::test]
async fn an_awaited_archive_outlasts_the_machine_it_names_and_the_fences_of_that_machine_do_not() -> Result<(), Box<dyn Error>> {
    let (former, project) = (declaring(&json!([]), on("old"))?, declaring(&json!([]), json!({}))?);
    let database = json!({ "database": { "instance": "store", "name": "shop" } });
    let fence = json!({ "evidence": { "kind": "gone", "server": "7" }, "at": Timestamp::UNIX_EPOCH });
    let condition = json!({ "machine:old": { "fences": { "instance:store/machine:old": fence }, "awaiting": [[database, pinned("store", "shop", &[DATABASE])]] } });
    let conditions = serde_path_to_error::deserialize::<_, BTreeMap<Id<{ Kind::Machine }>, Condition>>(condition)?;
    let studio = Studio::holding(|state| {
        state.declared = former.document().environments.first().cloned().map(Box::new);
        state.hosts.insert("machine:old".parse()?, "ssh-ed25519 AAAA".to_owned());
        state.conditions.clone_from(&conditions);
        Ok(())
    });
    let studio = studio.await?;
    let applied = studio.destroy(&project, ["machine:old".parse()?]).await?;
    let state = studio.state().await?;
    let left = conditions.into_iter().map(|(machine, condition)| (machine, Condition { fences: BTreeMap::new(), ..condition })).collect::<BTreeMap<_, _>>();
    assert_eq!((state.hosts.len(), state.conditions), (0, left), "{applied}");
    Ok(())
}

#[rstest]
#[case::a_docker_volume(|state: &mut Snapshot| {
    let storage = || NamedStorage::Machine { machine: None, created: Timestamp::UNIX_EPOCH };
    volume_in(state, "volume:first", "files", storage())?;
    volume_in(state, "volume:second", "files", storage())
})]
#[case::a_directory_of_a_disk(|state: &mut Snapshot| {
    let storage = || Ok::<_, InvalidValue>(NamedStorage::Disk { disk: Id::parse_name("data")?, directory: Uuid::from_u128(1), folder: Uuid::new_v4(), machine: Id::parse_name("web")? });
    volume_in(state, "volume:first", "first", storage()?)?;
    volume_in(state, "volume:second", "second", storage()?)
})]
#[case::a_directory_of_a_shared_filesystem(|state: &mut Snapshot| {
    volume_in(state, "volume:first", "first", shared_with(&["web"])?)?;
    volume_in(state, "volume:second", "second", shared_with(&["edge"])?)
})]
#[tokio::test]
async fn two_volumes_are_never_recorded_in_one_place(#[case] record: fn(&mut Snapshot) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let studio = Studio::holding(|_| Ok(())).await?;
    let claim = studio.store.open(&studio.environment, Scope::everything(), &holder()).await?;
    let refused = claim.update(record).await;
    claim.release().await?;
    let is_conflict = refused.as_ref().is_err_and(|error| matches!(error.downcast_ref(), Some(StateFailure::Conflict { .. })));
    assert_eq!((is_conflict, studio.state().await?.volumes), (true, Volumes::default()), "{refused:?}");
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
        let kept = studio.destroy(project, [data.parse()?]).await;
        assert!(matches!(&kept, Err(DeploymentError::Destination { name, .. }) if name == data), "recorded as protected and {reason}: {kept:?}");
    }
    let unnamed = studio.destroy(&released, []).await?;
    assert_eq!(studio.state().await?.volumes.anonymous.len(), 1, "data nobody named stays: {unnamed}");
    let applied = studio.destroy(&released, [data.parse()?]).await?;
    let target = Target::Resource(data.parse()?);
    assert!(applied.outcomes.iter().any(|outcome| outcome.target == target && outcome.settlement == Settlement::Forgotten), "{applied}");
    let state = studio.state().await?;
    assert_eq!((state.volumes.anonymous.len(), state.services.is_empty(), state.record(&data.parse()?).is_some_and(|held| held.current.is_some())), (0, true, false), "{applied}");
    assert_eq!(state.writers, BTreeMap::new(), "who writes to a server that is gone");
    Ok(())
}

#[tokio::test]
async fn a_copy_of_data_is_given_up_alone_and_never_the_one_that_writes() -> Result<(), Box<dyn Error>> {
    let studio = Studio::holding(|state| {
        data_on(state, "web", (DATABASE, None))?;
        joined_by(state, &["db", "web"])?;
        volume_on(state, "db", SERVER)
    });
    let instances = json!([{ "service": "postgres", "id": SERVER, "serves": ["app:shop"] }]);
    let project = declaring(&shop(&json!({ "db": { "postgres": {} } })), json!({ "machines": on("new").get("machines"), "instances": instances }))?;
    let (studio, [writer, copy]) = (studio.await?, ["web", "db"].map(|machine| format!("{SERVER}/machine:{machine}")));
    let refused = studio.destroy(&project, [writer.parse()?]).await;
    assert!(matches!(&refused, Err(DeploymentError::Destination { name, .. }) if *name == writer), "{refused:?}");
    let applied = studio.destroy(&project, [copy.parse()?]).await?;
    let state = studio.state().await?;
    let volumes = state.volumes.anonymous.keys().filter_map(|point| point.replica.machine().map(ToString::to_string)).collect::<Vec<_>>();
    assert_eq!((volumes, state.writers.len()), (vec!["web".to_owned()], 1), "{applied}");
    assert_eq!(members(state).into_keys().collect::<Vec<_>>(), ["machine:web"], "{applied}");
    Ok(())
}

#[tokio::test]
async fn a_bucket_another_app_uses_outlasts_the_app_that_owned_it() -> Result<(), Box<dyn Error>> {
    const READER: &str = "app:api/bucket:files";
    let studio = Studio::holding(|state| {
        data_on(state, "store", (BUCKET, None))?;
        let mut services = serde_json::to_value(&state.services)?;
        let ownership = services.pointer_mut("/instances/store/ownership").and_then(Value::as_object_mut).ok_or("the server has no owner")?;
        ownership.insert("readers".to_owned(), json!({ "api-files": { "owner": READER, "object": "shop" } }));
        state.services = serde_path_to_error::deserialize(services)?;
        record(state, READER, false, (share("api-files", Origin::Existing("shop".to_owned())), work::Outputs::None))
    });
    let studio = studio.await?;
    let using = shop(&json!({ "files": { "bucket": {} } })).to_string().replace("app:shop", "app:api");
    let apps = [shop(&json!({})), using.parse()?].iter().filter_map(Value::as_array).flatten().cloned().collect::<Value>();
    let overrides = json!([{ "app": "app:api", "resources": { "files": { "existing": "shop" } } }]);
    let project = declaring(&apps, json!({ "machines": on("store").get("machines"), "overrides": overrides }))?;
    let kept = studio.destroy(&project, [BUCKET.parse()?]).await;
    assert!(matches!(&kept, Err(DeploymentError::Destination { name, reason }) if name == BUCKET && reason.contains(READER)), "{kept:?}");
    Ok(())
}

#[rstest]
#[case::a_database(DATABASE, "db", json!({ "postgres": { "aliases": [DATABASE] } }), json!([]), true)]
#[case::a_bucket(BUCKET, "media", json!({ "bucket": { "aliases": [BUCKET] } }), json!([]), true)]
#[case::and_not_with_its_app(DATABASE, "db", json!({ "postgres": {} }), json!(["app:shop"]), false)]
#[tokio::test]
async fn a_share_that_another_app_takes_over_names_the_app_that_had_it(
    #[case] address: &str,
    #[case] key: &str,
    #[case] resource: Value,
    #[case] aliases: Value,
    #[case] is_passed: bool,
) -> Result<(), Box<dyn Error>> {
    let studio = Studio::holding(|state| data_on(state, "web", (address, None))).await?;
    let mut apps = shop(&json!({ key: resource }));
    let api = apps.get_mut(0).and_then(Value::as_object_mut).ok_or("no app is declared")?;
    api.extend([("id".to_owned(), json!("app:api")), ("aliases".to_owned(), aliases)]);
    let project = declaring(&apps, on("web"))?;
    let state = studio.store.clone().renaming(project.document()).read(&studio.environment).await?;
    let ownership = serde_json::to_value(&state.services)?.pointer("/instances/store/ownership").cloned().ok_or("the server has no owner")?;
    let former = is_passed.then(|| json!({ "shop": address }));
    assert_eq!((ownership.pointer("/shares/shop"), ownership.get("former")), (Some(&json!(address.replace("app:shop", "app:api"))), former.as_ref()), "{ownership}");
    Ok(())
}

#[rstest]
#[case::of_its_only_machine(&["web"], Some(&[("machine:edge", "web")][..]))]
#[case::of_the_second_of_two(&["db", "web"], Some(&[("machine:db", "db"), ("machine:edge", "web")][..]))]
#[case::to_one_that_has_a_server_too(&["edge", "web"], None)]
#[tokio::test]
async fn a_server_follows_the_new_name_of_its_machine(#[case] machines: &[&str], #[case] want: Option<&[(&str, &str)]>) -> Result<(), Box<dyn Error>> {
    let studio = Studio::holding(|state| {
        data_on(state, "web", (DATABASE, Some(SERVER)))?;
        joined_by(state, machines)
    });
    let instances = json!([{ "service": "postgres", "id": "instance:main", "aliases": [SERVER], "serves": ["app:shop"] }]);
    let machine = json!({ "id": "machine:edge", "aliases": ["machine:web"], "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } });
    let (studio, project) = (studio.await?, declaring(&shop(&json!({ "db": { "postgres": {} } })), json!({ "machines": [machine], "instances": instances }))?);
    let renamed = studio.store.clone().renaming(project.document()).read(&studio.environment).await;
    let want = want.map(|want| want.iter().map(|(machine, slot)| ((*machine).to_owned(), Some((*slot).to_owned()))).collect::<BTreeMap<_, _>>());
    match (renamed, want) {
        (Ok(state), Some(want)) => {
            let writers = state.writers.iter().map(|(instance, held)| (instance.to_string(), held.writer.to_string())).collect::<Vec<_>>();
            assert_eq!(writers, [("instance:main".to_owned(), "machine:edge".to_owned())], "who writes");
            assert_eq!(members(state), want, "each slot stays with its server");
        }
        (renamed, want) => assert!(matches!((&renamed, &want), (Err(StateFailure::Conflict { .. }), None)), "{:?} in place of {want:?}", renamed.map(members)),
    }
    Ok(())
}

#[tokio::test]
async fn a_server_stays_recorded_on_a_machine_that_left_for_as_long_as_its_volume_does() -> Result<(), Box<dyn Error>> {
    let former = declaring(&json!([]), on("old"))?;
    let studio = Studio::holding(|state| {
        data_on(state, "old", (DATABASE, None))?;
        joined_by(state, &["old", "web"])?;
        state.declared = former.document().environments.first().cloned().map(Box::new);
        Ok(())
    });
    let (studio, project) = (studio.await?, declaring(&json!([]), json!({}))?);
    let applied = studio.destroy(&project, ["machine:old".parse()?]).await?;
    let state = studio.state().await?;
    assert_eq!((state.hosts.len(), state.volumes.anonymous.len()), (0, 1), "{applied}");
    assert_eq!(members(state).into_keys().collect::<Vec<_>>(), ["machine:old", "machine:web"], "{applied}");
    Ok(())
}

#[rstest]
#[case::with_the_only_copy(&["web"], true)]
#[case::with_one_of_two_copies(&["edge", "web"], false)]
fn a_lost_machine_needs_an_archive_only_for_data_that_no_other_machine_holds(#[case] machines: &[&str], #[case] is_refused: bool) -> Result<(), Box<dyn Error>> {
    let web = json!({
        "id": "machine:web", "connection": { "user": "deploy", "identity": { "sshAgent": {} } },
        "capacity": { "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "fra1", "launch": { "image": "ubuntu-24-04-x64" } } }
    });
    let instances = json!([{ "service": "postgres", "id": SERVER, "serves": ["app:shop"] }]);
    let project = declaring(&shop(&json!({ "db": { "postgres": {} } })), json!({ "machines": [web], "instances": instances }))?;
    let ordered = project.document().environments.iter().flat_map(|named| &named.machines).next().map(MachineOrder::from).ok_or("no machine is declared")?;
    let gone = Supplied {
        object: ObjectReference { account: Some("token".to_owned()), ..ObjectReference::new::<Machine>(Identity { id: "7".to_owned(), immutable: "7".to_owned() }, Some(Uuid::from_u128(7))) },
        origin: Origin::Create,
        details: (),
    };
    connected(Shelf::digitalocean(|_| ()), |_, runtime| {
        let work = async {
            let studio = Studio::holding(|state| {
                data_on(state, "web", (DATABASE, None))?;
                record(state, "machine:web", false, (ordered.into(), work::Outputs::Machine(gone)))?;
                joined_by(state, machines)?;
                machines.iter().try_for_each(|machine| volume_on(state, machine, SERVER))
            });
            let mut studio = studio.await?;
            studio.host.definition = DefinitionSource::Document(serde_json::to_vec(project.document())?.into());
            let request = Replace { environment: studio.environment.clone(), machine: "machine:web".parse()?, abandon: Vec::new(), apply: false };
            let refused = invoke(request, &studio.run("machine replace"), &studio.host, Capture::default).await.err().map(|(failure, _)| failure.to_string());
            assert_eq!(refused.as_ref().map(|reason| reason.contains("holds data that no archive has")), is_refused.then_some(true), "{refused:?}");
            Ok(())
        };
        temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(Box::pin(work)))
    })
}

#[rstest]
#[case::a_database(DATABASE, json!({ "database": { "instance": "store", "name": "shop" } }), pinned("store", "shop", &[DATABASE]))]
#[case::a_bucket(BUCKET, json!({ "bucket": { "owner": BUCKET, "instance": "store", "name": "shop", "writable": true } }), pinned(BUCKET, "bucket", &[BUCKET]))]
#[tokio::test]
async fn data_of_a_lost_machine_stays_recorded_until_it_is_restored(#[case] data: &str, #[case] held: Value, #[case] archive: Value) -> Result<(), Box<dyn Error>> {
    let studio = Studio::holding(|state| {
        data_on(state, "old", (data, None))?;
        state.conditions = serde_path_to_error::deserialize(json!({ "machine:old": { "awaiting": [[held, archive]] } }))?;
        Ok(())
    });
    let (studio, project) = (studio.await?, declaring(&json!([]), on("new"))?);
    let refused = studio.destroy(&project, [data.parse()?]).await;
    let state = studio.state().await?;
    let is_recorded = state.record(&data.parse()?).is_some_and(|held| held.current.is_some());
    assert_eq!((state.volumes.anonymous.len(), is_recorded), (1, true), "its archive waits to be restored: {refused:?}");
    assert!(matches!(&refused, Err(DeploymentError::Destination { name, .. }) if name == data), "{refused:?}");
    Ok(())
}
