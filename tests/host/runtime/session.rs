use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, NetworkCreateRequest, VolumeCreateRequest};
use bollard::query_parameters::CreateContainerOptions;
use futures::future::join_all;
use serde_json::json;
use sqlx::{Connection, PgConnection};
use sysexits::ExitCode;
use tempfile::TempDir;
use url::Url;
use zirbana_deployment::development::sessions::{SessionKey, SessionProcess, Status};
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::ownership::NAMESPACE;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Current, Phase};
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Label, Owner, Project};
use zirbana_docker_tests::Object;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_fixtures::FixtureError;
use zirbana_leases::LeaseError;
use zirbana_leases::pool::{Occupancy, State};
use zirbana_leases::server::wait_ready;
use zirbana_resources::{App, AppProcess, Endpoint, RelationalDatabase, Request, Resource};

use crate::support::checkout::{Checkout, Up, page, printing, serving, site, whole, with};
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::fixtures::{Holder, Inventory, artifacts, database, engine_at, tenants, until};
use crate::support::{BUSYBOX, ENGINE, home, own, own_home, session, session_on, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const DB: Resource<RelationalDatabase, Request> = Resource::new("notes", "ZIRBANA_DB").with_request(Request { key: "db", declaration: "{}", local: None });

const NOTES: App = App { name: "notes" };

const SITE: &str = "app:site/process:web";

const WEB: AppProcess<Endpoint> = AppProcess::new("notes", "web");

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Objects {
    here: Inventory,
    elsewhere: Inventory,
    artifacts: BTreeSet<String>,
}

impl Objects {
    fn beside(&self, Inventory { containers, networks, volumes }: &Inventory) -> Self {
        let here = Inventory { containers: &self.here.containers | containers, networks: &self.here.networks | networks, volumes: &self.here.volumes | volumes };
        Self { here, ..self.clone() }
    }
}

struct Homes {
    docker: Docker,
    trial: Checkout,
    identity: String,
    elsewhere: TempDir,
    other_identity: String,
}

impl Homes {
    async fn new(purpose: &str) -> Result<Self, Box<dyn Error>> {
        let (docker, elsewhere) = (local_docker().await?, home()?);
        let trial = Checkout::new(&docker, purpose)?;
        let (identity, other_identity) = (own_home(&docker, trial.home.path())?, own_home(&docker, elsewhere.path())?);
        own(&docker, &[Object::Image(&format!("{NAMESPACE}/{}.*/*", trial.backend))])?;
        let amber = site(&trial, "amber")?;
        trial.write("notes/index.html", "amber")?;
        let notes = with(amber.clone(), &json!({ "id": "app:notes", "source": { "files": { "folder": "notes" } }, "resources": { "db": { "postgres": {} } } }));
        trial.define(&json!({ "apps": [amber, notes] }))?;
        Ok(Self { docker, trial, identity, elsewhere, other_identity })
    }

    async fn objects(&self) -> Result<Objects, Box<dyn Error>> {
        let Self { docker, trial, identity, other_identity, .. } = self;
        let (here, elsewhere, artifacts) = tokio::join!(Inventory::of_home(docker, identity), Inventory::of_home(docker, other_identity), artifacts(trial));
        Ok(Objects { here: here?, elsewhere: elsewhere?, artifacts: artifacts? })
    }

    async fn owner(&self, engine: &Engine) -> Result<Owner, Box<dyn Error>> { Ok(SessionProcess::connect(self.trial.home.path(), engine, &self.docker).await?.owner("left")) }

    async fn allocate_for_strangers(&self) -> Result<Objects, Box<dyn Error>> {
        let own = self.owner(&Engine::read(ENGINE.into())?).await?;
        let malformed = Owner { engine: "../../other".to_owned(), ..own.clone() };
        for owner in [Owner { home: self.other_identity.clone(), ..own }, malformed] {
            allocate(&self.docker, owner).await?;
        }
        self.objects().await
    }

    async fn allocate_for_former_engine(&self) -> Result<Inventory, Box<dyn Error>> {
        let mut former = Engine::read(ENGINE.into())?;
        "0.0.1-former".clone_into(&mut former.version);
        allocate(&self.docker, self.owner(&former).await?).await
    }

    async fn reaper(&self) -> Result<String, Box<dyn Error>> {
        let labelled = self.docker.containers(HashMap::from([("label".to_owned(), vec![format!("{}={}", NAMESPACE.key(Label::Home), self.identity)])])).await?;
        let reaper = labelled.iter().flat_map(names).find(|name| name.starts_with(&format!("{NAMESPACE}.reaper.")));
        Ok(reaper.ok_or("no reaper runs for the session process")?.to_owned())
    }
}

async fn allocate(docker: &Docker, owner: Owner) -> Result<Inventory, Box<dyn Error>> {
    let name = unique("owned");
    let labels = Some(Project::new(NAMESPACE, name.clone()).owned_by(owner).labels());
    docker.api().create_network(NetworkCreateRequest { name: name.clone(), labels: labels.clone(), ..NetworkCreateRequest::default() }).await?;
    docker.api().create_volume(VolumeCreateRequest { name: Some(name.clone()), labels: labels.clone(), ..VolumeCreateRequest::default() }).await?;
    let mount = Mount { target: Some("/data".to_owned()), source: Some(name.clone()), typ: Some(MountType::VOLUME), ..Mount::default() };
    let host_config = Some(HostConfig { network_mode: Some(name.clone()), mounts: Some(vec![mount]), init: Some(true), ..HostConfig::default() });
    let cmd = Some(["tail", "-f", "/dev/null"].map(str::to_owned).into());
    let body = ContainerCreateBody { image: Some(BUSYBOX.to_owned()), cmd, labels, host_config, ..ContainerCreateBody::default() };
    let made = docker.api().create_container(Some(CreateContainerOptions { name: Some(name.clone()), ..CreateContainerOptions::default() }), body).await?;
    docker.launch(&made.id).await?;
    let named = || BTreeSet::from([name.clone()]);
    Ok(Inventory { containers: named(), networks: named(), volumes: named() })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DEATHS]

#[tokio::test]
async fn a_killed_test_process_or_up_takes_along_what_it_held_and_nothing_else() -> Result<(), Box<dyn Error>> {
    let homes = Homes::new("killed").await?;
    let Homes { trial, elsewhere, .. } = &homes;
    let endpoint = docker_host()?;
    let _beside = session(elsewhere.path()).await?;
    let mut neighbor = Holder::start(elsewhere.path(), elsewhere.path(), &endpoint)?;
    let theirs = neighbor.acquire(&database("shared")).await?;
    let _process = session(trial.home.path()).await?;
    let lasting = engine_at(trial.home.path(), trial.root.path())?.fixture(NOTES).await?;
    let mut observer = PgConnection::connect(&lasting.resource(DB)?.url).await?;
    let (leased, granted) = (homes.objects().await?, tenants(&mut observer).await?);
    let up = Up::start(&mut trial.engine(&["up", "app:site"])?).await?;
    whole(&up.session)?;
    let running = homes.objects().await?;

    let mut dying = Holder::start(trial.home.path(), trial.root.path(), &endpoint)?;
    let lost = dying.acquire(&json!({ "app": "notes" })).await?;
    let mut open = PgConnection::connect(lost.values.url("db")?).await?;
    sqlx::raw_sql("BEGIN; CREATE TABLE line (body text)").execute(&mut open).await?;
    assert_ne!(homes.objects().await?, running, "what a second lease adds");
    assert_ne!(tenants(&mut observer).await?, granted, "what a second lease adds to the server of both");
    dying.killed().await?;
    assert_eq!(until(async || homes.objects().await, |now| *now == running).await?, running, "after one of two test processes was killed");
    assert_eq!(until(async || tenants(&mut observer).await, |now| *now == granted).await?, granted, "databases and roles, one of which a connection still used");
    assert_eq!(page(&up.session, SITE).await?, "amber", "the session beside it");

    up.killed().await?;
    assert_eq!(until(async || homes.objects().await, |now| *now == leased).await?, leased, "after `up` was killed");
    assert_eq!(reqwest::get(&lasting.process(WEB)?.url).await?.error_for_status()?.text().await?, "amber", "the leased app beside it");

    PgConnection::connect(theirs.values.url("db")?).await?.close().await?;
    neighbor.leave().await?;
    let alone = Objects { elsewhere: Inventory::default(), ..leased };
    assert_eq!(until(async || homes.objects().await, |now| *now == alone).await?, alone, "once the test of another home ended");
    Ok(observer.ping().await?)
}

#[tokio::test]
async fn the_reaper_ends_what_a_killed_session_process_held_and_the_next_process_what_is_left_of_all_former_ones() -> Result<(), Box<dyn Error>> {
    let homes = Homes::new("reaped").await?;
    let Homes { trial, .. } = &homes;
    let clean = homes.allocate_for_strangers().await?;
    let mut process = session(trial.home.path()).await?;
    let lost = engine_at(trial.home.path(), trial.root.path())?.fixture(NOTES).await?;
    let leased = homes.objects().await?;
    assert_ne!(leased.artifacts, clean.artifacts, "the image and the folder of a leased app");
    let former = homes.allocate_for_former_engine().await?;

    process.kill().await?;
    assert_matches!(lost.release().await, Err(FixtureError::Ended { .. } | FixtureError::Refused { .. }), "a lease whose session process was killed");
    let reaped = Objects { artifacts: leased.artifacts, ..clean.beside(&former) };
    assert_eq!(until(async || homes.objects().await, |now| *now == reaped).await?, reaped, "what the reaper leaves");
    let _next = session(trial.home.path()).await?;
    assert_eq!(homes.objects().await?, clean, "once the next session process runs");
    Ok(())
}

#[tokio::test]
async fn a_session_process_that_loses_its_reaper_ends_and_takes_its_own_objects_along() -> Result<(), Box<dyn Error>> {
    let homes = Homes::new("unwatched").await?;
    let Homes { docker, trial, .. } = &homes;
    let clean = homes.allocate_for_strangers().await?;
    let mut process = session(trial.home.path()).await?;
    let lost = engine_at(trial.home.path(), trial.root.path())?.fixture(NOTES).await?;
    let left = clean.beside(&homes.allocate_for_former_engine().await?);

    docker.remove(&homes.reaper().await?).await?;
    assert_eq!(until(async || homes.objects().await, |now| *now == left).await?, left, "after the reaper was killed");
    process.wait().await?.exit_ok()?;
    assert_matches!(lost.release().await, Err(FixtureError::Ended { .. } | FixtureError::Refused { .. }), "a lease whose reaper was killed");
    Ok(())
}

#[tokio::test]
async fn prune_ends_what_a_session_process_without_a_reaper_left_and_the_image_of_its_deleted_checkout() -> Result<(), Box<dyn Error>> {
    let homes = Homes::new("pruned").await?;
    let Homes { docker, trial, .. } = &homes;
    let busybox = docker.acquire(&BUSYBOX.parse()?, None).await?;
    docker.tag_image(busybox.id.as_ref(), &format!("{NAMESPACE}/{}.local-elsewhere-0123456789ab/site:kept", trial.backend)).await?;
    let clean = homes.allocate_for_strangers().await?;
    let mut process = session_on(trial.home.path(), docker, false).await?;
    let lost = engine_at(trial.home.path(), trial.root.path())?.fixture(NOTES).await?;
    let up = Up::start(&mut trial.engine(&["up", "app:site"])?).await?;
    whole(&up.session)?;
    homes.allocate_for_former_engine().await?;

    process.kill().await?;
    up.killed().await?;
    assert_matches!(lost.release().await, Err(FixtureError::Ended { .. } | FixtureError::Refused { .. }), "a lease whose session process was killed");
    let artifacts = homes.objects().await?.artifacts;
    assert!(artifacts.iter().any(|artifact| artifact.contains(&trial.project.name)), "no image of the checkout outlasts its session process: {artifacts:?}");
    fs_err::remove_dir_all(trial.root.path())?;
    succeeded(trial.engine(&["prune"])?.current_dir(trial.home.path()).output().await?)?;
    assert_eq!(homes.objects().await?, clean, "what `prune` leaves, with the image another checkout of this backend has");
    Ok(())
}

// --- [CHECKOUTS]

#[tokio::test]
async fn a_session_starts_while_the_former_one_of_its_checkout_ends() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "handover")?;
    trial.define(&json!({ "apps": [printing("site", "amber")] }))?;
    let _session = trial.session_process().await?;
    let engine = Engine::read(ENGINE.into())?;
    let mut observer = SessionProcess::connect(trial.home.path(), &engine, &docker).await?.client().await?;
    let key = SessionKey::checkout(trial.project.name.as_str());

    let former = trial.up().await?;
    whole(&former.session)?;
    let ending = serving(&former.session, SITE)?.container.clone().ok_or("the session names no container")?;
    let holding = LockFile::new(EngineHome::User(trial.home.path()).path(Location::CheckoutLock { project: &trial.project.name })).lock_async(Access::Exclusive).await?;
    former.interrupted().await?;
    let closing = Some(Occupancy { members: 0, state: State::Changing });
    let occupancy = async || {
        let Status { sessions, .. } = observer.status().await?;
        Ok::<_, Box<dyn Error>>(sessions.into_iter().find_map(|(session, occupancy)| (session == key).then_some(occupancy)))
    };
    assert_eq!(until(occupancy, |now| *now == closing).await?, closing, "the session while a command holds its checkout");
    let releasing = async {
        let held = docker.container(&ending).await;
        drop(holding);
        held
    };
    let (next, held) = tokio::join!(trial.up(), releasing);
    assert!(held?.is_some(), "an ending session removes nothing before it holds its checkout");
    let next = next?;
    whole(&next.session)?;
    assert_ne!(serving(&next.session, SITE)?.container.as_ref(), Some(&ending), "container of the next session");
    assert_eq!(page(&next.session, SITE).await?, "amber");
    next.interrupted().await
}

#[tokio::test]
async fn a_session_shares_its_checkout_with_what_outlasts_it_and_takes_its_image_along() -> Result<(), Box<dyn Error>> {
    const SEARCH: &str = "container:search";
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "outlasting")?;
    let docs = with(site(&trial, "amber")?, &json!({ "resources": { "sessions": { "kv": {} } } }));
    let search = json!({ "id": SEARCH, "image": BUSYBOX, "command": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } });
    trial.define(&json!({ "apps": [docs], "local": { "containers": [search] } }))?;
    let _session = trial.session_process().await?;
    let network = trial.project.network().name;

    let first = trial.up().await?;
    whole(&first.session)?;
    assert_ne!(artifacts(&trial).await?, BTreeSet::new(), "the image that serves");
    let refused = trial.engine(&["apply"])?.output().await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::TempFail), "an apply beside the session: {refused:?}");
    first.interrupted().await?;
    trial.closed().await?;
    let lasting = trial.components().await?;
    assert_eq!(lasting.keys().collect::<Vec<_>>(), [SEARCH], "what runs between sessions");
    assert!(docker.network(&network).await?.is_some(), "the network of what still runs is gone");
    assert_eq!(artifacts(&trial).await?, BTreeSet::new(), "images between sessions");

    trial.converge().await?;
    let installed = trial.components().await?;
    assert_eq!((installed.get(SEARCH), installed.len()), (lasting.get(SEARCH), 2), "an apply keeps the container and installs the server beside it");
    join_all(installed.values().map(|id| docker.stop(id))).await.into_iter().collect::<Result<(), _>>()?;
    docker.api().remove_network(&network).await?;
    trial.define(&json!({ "apps": [docs] }))?;
    let repaired = trial.up().await?;
    whole(&repaired.session)?;
    assert_eq!(page(&repaired.session, SITE).await?, "amber", "a session after its network was removed");
    repaired.interrupted().await
}

#[tokio::test]
async fn a_session_runs_the_apps_beside_one_that_asks_for_sign_in_and_gives_them_the_collector() -> Result<(), Box<dyn Error>> {
    const COLLECTOR: &str = "http://collector.example:4318";
    let trial = Checkout::new(&local_docker().await?, "sign-in")?;
    let desk = with(printing("desk", "open"), &json!({ "resources": { "login": { "identity": {} } } }));
    trial.define(&json!({ "telemetry": { "endpoint": COLLECTOR }, "apps": [desk, printing("notes", "open")] }))?;
    let _session = trial.session_process().await?;
    let up = trial.up().await?;
    let desk = up.session.components.get(&"app:desk/process:web".parse()?).map(|component| (&component.current, &component.update));
    assert_matches!(desk, Some((Current::Absent, Some(Phase::Withheld { .. }))), "{:?}", up.session);
    let notes = serving(&up.session, "app:notes/process:web")?.container.as_deref().ok_or("the session names no container")?;
    let env = trial.docker.container(notes).await?.and_then(|held| held.inspection.config?.env).unwrap_or_default();
    let value = |name: &str| env.iter().filter_map(|entry| entry.split_once('=')).find_map(|(key, value)| (key == name).then_some(value));
    let collector = value("OTEL_EXPORTER_OTLP_ENDPOINT").map(Url::parse).transpose()?;
    assert_eq!((collector, value("OTEL_SERVICE_NAME")), (Some(COLLECTOR.parse()?), Some("notes")), "{env:?}");
    up.interrupted().await
}

#[tokio::test]
async fn a_session_process_refuses_a_socket_that_reaches_another_docker() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let socket = docker.host().local_socket().ok_or("the engine has no local socket")?;
    let (home, engine, daemon) = (home()?, Engine::read(ENGINE.into())?, unique("daemon"));
    let process = SessionProcess::new(home.path(), &engine, socket, daemon.clone())?;
    let mut report = Vec::new();
    let served = Box::pin(process.serve(Duration::ZERO, Duration::ZERO, false, &mut report, pending())).await;
    assert!(served.is_err(), "it serves sessions at a Docker that nobody asked for");
    assert_matches!(wait_ready(report.as_slice()).await, Err(LeaseError::Refused(refused)) if refused.message.contains(&daemon), "what the command that started it hears");
    Ok(())
}
