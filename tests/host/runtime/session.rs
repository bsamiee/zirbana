use core::assert_matches;
use std::collections::{BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, NetworkCreateRequest, VolumeCreateRequest};
use bollard::query_parameters::CreateContainerOptions;
use futures::future::join_all;
use serde_json::json;
use sqlx::{Connection, PgConnection};
use sysexits::ExitCode;
use tempfile::TempDir;
use url::Url;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{app, files, identity, kv, local, postgres, telemetry};
use zirbana_deployment::development::sessions::SessionProcess;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::ownership::NAMESPACE;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Current, Phase};
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Label, Owner, Project};
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_fixtures::FixtureError;
use zirbana_leases::pool::{Occupancy, State};
use zirbana_resources::{App, AppProcess, Endpoint, RelationalDatabase, Request, Resource};

use crate::support::checkout::{Checkout, Up, container, page};
use crate::support::endpoint::docker_host;
use crate::support::fixtures::{Holder, Inventory, artifacts, database, settles, tenants};
use crate::support::programs::{idle_container, site};
use crate::support::{BUSYBOX, ENGINE, Invocation, home, own_home, session, session_on, unique};

// --- [VALUES] --------------------------------------------------------------------------

const DB: Resource<RelationalDatabase, Request> = Resource::new("notes", "ZIRBANA_DB").with_request(Request { key: "db", declaration: "{}", local: None });

const NOTES: App = App { name: "notes" };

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
    trial: Checkout,
    identity: String,
    elsewhere: TempDir,
    other_identity: String,
    site: zirbana_declarations::App,
}

impl Homes {
    async fn new(purpose: &str) -> Outcome<Self> {
        let (trial, elsewhere) = (Checkout::new(purpose).await?, home()?);
        let (identity, other_identity) = (own_home(&trial.docker, trial.home.path())?, own_home(&trial.docker, elsewhere.path())?);
        trial.write("notes/index.html", "amber")?;
        let site = trial.static_site("amber")?;
        trial.declare(&trial.backend().apps([site.clone(), app("notes", files("notes")).resources("db", postgres())]))?;
        Ok(Self { trial, identity, elsewhere, other_identity, site })
    }

    async fn objects(&self) -> Outcome<Objects> {
        let Self { trial, identity, other_identity, .. } = self;
        let (here, elsewhere, artifacts) = tokio::join!(Inventory::of_home(&trial.docker, identity), Inventory::of_home(&trial.docker, other_identity), artifacts(trial));
        Ok(Objects { here: here?, elsewhere: elsewhere?, artifacts: artifacts? })
    }

    async fn owner(&self, engine: &Engine) -> Outcome<Owner> { Ok(SessionProcess::connect(self.trial.home.path(), engine, &self.trial.docker).await?.owner("left")) }

    async fn allocate_for_strangers(&self) -> Outcome<Objects> {
        let own = self.owner(&Engine::read(ENGINE.into())?).await?;
        let malformed = Owner { engine: "../../other".to_owned(), ..own.clone() };
        for owner in [Owner { home: self.other_identity.clone(), ..own }, malformed] {
            allocate(&self.trial.docker, owner).await?;
        }
        self.objects().await
    }

    async fn allocate_for_former_engine(&self) -> Outcome<Inventory> {
        let mut former = Engine::read(ENGINE.into())?;
        "0.0.1-former".clone_into(&mut former.version);
        allocate(&self.trial.docker, self.owner(&former).await?).await
    }

    async fn reaper(&self) -> Outcome<String> {
        let labelled = self.trial.docker.containers(HashMap::from([("label".to_owned(), vec![format!("{}={}", NAMESPACE.key(Label::Home), self.identity)])])).await?;
        let reaper = labelled.iter().flat_map(names).find(|name| name.starts_with(&format!("{NAMESPACE}.reaper.")));
        Ok(reaper.ok_or("no reaper runs for the session process")?.to_owned())
    }
}

async fn allocate(docker: &Docker, owner: Owner) -> Outcome<Inventory> {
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
async fn a_killed_test_process_or_up_takes_along_what_it_held_and_nothing_else() -> Outcome {
    let homes = Homes::new("killed").await?;
    let Homes { trial, elsewhere, site, .. } = &homes;
    let endpoint = docker_host()?;
    let _beside = session(elsewhere.path()).await?;
    let mut neighbor = Holder::start(elsewhere.path(), elsewhere.path(), &endpoint)?;
    let theirs = neighbor.acquire(&database("shared")).await?;
    let _process = session(trial.home.path()).await?;
    let lasting = trial.fixtures()?.fixture(NOTES).await?;
    let mut observer = PgConnection::connect(&lasting.resource(DB)?.url).await?;
    let (leased, granted) = (homes.objects().await?, tenants(&mut observer).await?);
    let up = Up::start(&mut trial.engine(&["up", &homes.site.address()])).await?;
    let running = homes.objects().await?;

    let mut dying = Holder::start(trial.home.path(), trial.root.path(), &endpoint)?;
    let lost = dying.acquire(&json!({ "app": "notes" })).await?;
    let mut open = PgConnection::connect(lost.values.url("db")?).await?;
    sqlx::raw_sql("BEGIN; CREATE TABLE line (body text)").execute(&mut open).await?;
    assert_ne!(homes.objects().await?, running, "what a second lease adds");
    assert_ne!(tenants(&mut observer).await?, granted, "what a second lease adds to the server of both");
    dying.killed().await?;
    settles(async || homes.objects().await, running, "after one of two test processes was killed").await?;
    settles(async || tenants(&mut observer).await, granted, "databases and roles, one of which a connection still used").await?;
    assert_eq!(page(&up.session, site).await?, "amber", "the session beside it");

    up.killed().await?;
    settles(async || homes.objects().await, leased.clone(), "after `up` was killed").await?;
    assert_eq!(reqwest::get(&lasting.process(WEB)?.url).await?.error_for_status()?.text().await?, "amber", "the leased app beside it");

    PgConnection::connect(theirs.values.url("db")?).await?.close().await?;
    neighbor.leave().await?;
    settles(async || homes.objects().await, Objects { elsewhere: Inventory::default(), ..leased }, "once the test of another home ended").await?;
    Ok(observer.ping().await?)
}

#[tokio::test]
async fn the_reaper_ends_what_a_killed_session_process_held_and_the_next_process_what_is_left_of_all_former_ones() -> Outcome {
    let homes = Homes::new("reaped").await?;
    let Homes { trial, .. } = &homes;
    let clean = homes.allocate_for_strangers().await?;
    let mut process = session(trial.home.path()).await?;
    let lost = trial.fixtures()?.fixture(NOTES).await?;
    let leased = homes.objects().await?;
    assert_ne!(leased.artifacts, clean.artifacts, "the image and the folder of a leased app");
    let former = homes.allocate_for_former_engine().await?;

    process.kill().await?;
    assert_matches!(lost.release().await, Err(FixtureError::Ended { .. } | FixtureError::Refused { .. }), "a lease whose session process was killed");
    settles(async || homes.objects().await, Objects { artifacts: leased.artifacts, ..clean.beside(&former) }, "what the reaper leaves").await?;
    let _next = session(trial.home.path()).await?;
    assert_eq!(homes.objects().await?, clean, "once the next session process runs");
    Ok(())
}

#[tokio::test]
async fn a_session_process_that_loses_its_reaper_ends_and_takes_its_own_objects_along() -> Outcome {
    let homes = Homes::new("unwatched").await?;
    let trial = &homes.trial;
    let clean = homes.allocate_for_strangers().await?;
    let mut process = session(trial.home.path()).await?;
    let lost = trial.fixtures()?.fixture(NOTES).await?;
    let left = clean.beside(&homes.allocate_for_former_engine().await?);

    trial.docker.remove(&homes.reaper().await?).await?;
    settles(async || homes.objects().await, left, "after the reaper was killed").await?;
    process.wait().await?.exit_ok()?;
    assert_matches!(lost.release().await, Err(FixtureError::Ended { .. } | FixtureError::Refused { .. }), "a lease whose reaper was killed");
    Ok(())
}

#[tokio::test]
async fn prune_ends_what_a_session_process_without_a_reaper_left_and_the_image_of_its_deleted_checkout() -> Outcome {
    let homes = Homes::new("pruned").await?;
    let (trial, docker) = (&homes.trial, &homes.trial.docker);
    let busybox = docker.acquire(&BUSYBOX.parse()?, None).await?;
    docker.tag_image(busybox.id.as_ref(), &format!("{NAMESPACE}/{}.local-elsewhere-0123456789ab/site:kept", trial.backend)).await?;
    let clean = homes.allocate_for_strangers().await?;
    let mut process = session_on(trial.home.path(), docker, false).await?;
    let lost = trial.fixtures()?.fixture(NOTES).await?;
    let up = Up::start(&mut trial.engine(&["up", &homes.site.address()])).await?;
    homes.allocate_for_former_engine().await?;

    process.kill().await?;
    up.killed().await?;
    assert_matches!(lost.release().await, Err(FixtureError::Ended { .. } | FixtureError::Refused { .. }), "a lease whose session process was killed");
    let artifacts = homes.objects().await?.artifacts;
    assert!(artifacts.iter().any(|artifact| artifact.contains(&trial.docker.project.name)), "no image of the checkout outlasts its session process: {artifacts:?}");
    fs_err::remove_dir_all(trial.root.path())?;
    trial.engine(&["prune"]).current_dir(trial.home.path()).text().await?;
    assert_eq!(homes.objects().await?, clean, "what `prune` leaves, with the image another checkout of this backend has");
    Ok(())
}

// --- [CHECKOUTS]

#[tokio::test]
async fn a_session_starts_while_the_former_one_of_its_checkout_ends() -> Outcome {
    let (trial, site) = (Checkout::new("handover").await?, site("site", "amber"));
    trial.declare(&trial.backend().apps(&site))?;
    let _session = trial.session_process().await?;
    let sessions = trial.sessions().await?;

    let former = trial.up().await?;
    let ending = container(&former.session, &site)?.to_owned();
    let holding = LockFile::new(EngineHome::User(trial.home.path()).path(Location::CheckoutLock { project: &trial.docker.project.name })).lock_async(Access::Exclusive).await?;
    former.interrupted().await?;
    settles(async || trial.occupancy(&sessions).await, Some(Occupancy { members: 0, state: State::Changing }), "the session while a command holds its checkout").await?;
    let releasing = async {
        let held = trial.docker.container(&ending).await;
        drop(holding);
        held
    };
    let (next, held) = tokio::join!(trial.up(), releasing);
    assert!(held?.is_some(), "an ending session removes nothing before it holds its checkout");
    let next = next?;
    assert_ne!(container(&next.session, &site)?, ending, "container of the next session");
    assert_eq!(page(&next.session, &site).await?, "amber");
    next.interrupted().await
}

#[tokio::test]
async fn a_session_shares_its_checkout_with_what_outlasts_it_and_takes_its_image_along() -> Outcome {
    let (trial, search) = (Checkout::new("outlasting").await?, idle_container("search"));
    let (site, container) = (trial.static_site("amber")?.resources("sessions", kv()), search.address().parse::<Address>()?);
    let backend = trial.backend().apps(&site);
    trial.declare(&backend.clone().local(local().containers(&search)))?;
    let _session = trial.session_process().await?;
    let network = trial.docker.project.network().name;

    let first = trial.up().await?;
    assert_ne!(artifacts(&trial).await?, BTreeSet::new(), "the image that serves");
    trial.engine(&["apply"]).refused(ExitCode::TempFail).await.map_err(|failure| format!("an apply beside the session: {failure}"))?;
    first.interrupted().await?;
    trial.closed().await?;
    let lasting = trial.docker.components().await?;
    assert_eq!(lasting.keys().collect::<Vec<_>>(), [&container], "what runs between sessions");
    assert!(trial.docker.network(&network).await?.is_some(), "the network of what still runs is gone");
    assert_eq!(artifacts(&trial).await?, BTreeSet::new(), "images between sessions");

    trial.converge().await?;
    let installed = trial.docker.components().await?;
    assert_eq!((installed.get(&container), installed.len()), (lasting.get(&container), 2), "an apply keeps the container and installs the server beside it");
    join_all(installed.values().map(|id| trial.docker.stop(id))).await.into_iter().collect::<Result<(), _>>()?;
    trial.docker.api().remove_network(&network).await?;
    trial.declare(&backend)?;
    let repaired = trial.up().await?;
    assert_eq!(page(&repaired.session, &site).await?, "amber", "a session after its network was removed");
    repaired.interrupted().await
}

#[tokio::test]
async fn a_session_runs_the_apps_beside_one_that_asks_for_sign_in_and_gives_them_the_collector() -> Outcome {
    const COLLECTOR: &str = "http://collector.example:4318";
    let trial = Checkout::new("sign-in").await?;
    let (desk, notes) = (site("desk", "open").resources("login", identity()), site("notes", "open"));
    trial.declare(&trial.backend().telemetry(telemetry(COLLECTOR)).apps([&desk, &notes]))?;
    let _session = trial.session_process().await?;
    let up = Up::open(&mut trial.engine(&["up"])).await?;
    let desk = up.session.components.get(&desk.select("web").address().parse()?).map(|component| (&component.current, &component.update));
    assert_matches!(desk, Some((Current::Absent, Some(Phase::Withheld { .. }))), "{:?}", up.session);
    let env = trial.docker.container(container(&up.session, &notes)?).await?.and_then(|held| held.inspection.config?.env).unwrap_or_default();
    let value = |name: &str| env.iter().filter_map(|entry| entry.split_once('=')).find_map(|(key, value)| (key == name).then_some(value));
    let collector = value("OTEL_EXPORTER_OTLP_ENDPOINT").map(Url::parse).transpose()?;
    assert_eq!((collector, value("OTEL_SERVICE_NAME")), (Some(COLLECTOR.parse()?), Some("notes")), "{env:?}");
    up.interrupted().await
}
