use core::assert_matches;
use std::collections::{BTreeSet, HashMap};
use std::io;

use futures::future::join_all;
use itertools::Itertools;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use sysexits::ExitCode;
use url::Url;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{app, files, identity, kv, local, postgres, telemetry};
use zirbana_deployment::development::sessions::SessionProcess;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::ownership::{NAMESPACE, home_identity};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Component, ComponentUpdate, Current, Phase};
use zirbana_docker::containers::names;
use zirbana_docker::{Label, Owner, Project};
use zirbana_docker_tests::docker;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_fixtures::{FailureClass, FixtureError};
use zirbana_leases::pool::{Occupancy, State};
use zirbana_resources::{App, AppProcess, Endpoint, RelationalDatabase, Request, Resource};

use crate::support::checkout::{Checkout, Up, component, container, fetched, page};
use crate::support::fixtures::{Holder, Kind, settles, tenants};
use crate::support::programs::{idle_container, site};
use crate::support::{BUSYBOX, ENGINE, Invocation, unique};

// --- [VALUES] --------------------------------------------------------------------------

const NOTES: App = App { name: "notes" };

// --- [TYPES] ---------------------------------------------------------------------------

struct Homes {
    trial: Checkout,
    elsewhere: Checkout,
    site: zirbana_declarations::App,
}

impl Homes {
    async fn of(trial: Checkout) -> Outcome<Self> {
        trial.write("notes/index.html", "amber")?;
        let site = trial.static_site("amber")?;
        trial.declare(&trial.backend().apps([site.clone(), app("notes", files("notes")).resources("db", postgres())]))?;
        Ok(Self { trial, elsewhere: Checkout::new("elsewhere").await?, site })
    }

    async fn objects(&self) -> Outcome<BTreeSet<(Kind, String)>> { Ok(&self.trial.objects().await? | &self.elsewhere.objects().await?) }

    async fn reaper(&self) -> Outcome<String> {
        let home = format!("{}={}", NAMESPACE.key(Label::Home), home_identity(EngineHome::User(self.trial.home.path()))?);
        let labelled = self.trial.docker.containers(HashMap::from([("label".to_owned(), vec![home])])).await?;
        let reaper = labelled.iter().flat_map(names).find(|name| name.starts_with(&format!("{NAMESPACE}.reaper.")));
        Ok(reaper.ok_or("no reaper runs for the session process")?.to_owned())
    }

    async fn allocate_for_strangers(&self) -> Outcome<BTreeSet<(Kind, String)>> {
        let engine = Engine::read(ENGINE.into())?;
        allocate(owner(&self.elsewhere, &engine).await?)?;
        allocate(Owner { engine: "../../other".to_owned(), ..owner(&self.trial, &engine).await? })?;
        self.objects().await
    }

    async fn allocate_for_former_engine(&self) -> Outcome<BTreeSet<(Kind, String)>> {
        let mut former = Engine::read(ENGINE.into())?;
        "0.0.1-former".clone_into(&mut former.version);
        allocate(owner(&self.trial, &former).await?)?;
        self.objects().await
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn owner(checkout: &Checkout, engine: &Engine) -> Outcome<Owner> { Ok(SessionProcess::connect(checkout.home.path(), engine, &checkout.docker).await?.owner("left")) }

fn allocate(owner: Owner) -> io::Result<()> {
    let name = unique("owned");
    let labels = Project::new(NAMESPACE, name.clone()).owned_by(owner).labels().into_iter().map(|(key, value)| format!("--label={key}={value}")).collect_vec();
    let labelled = |create: &[&str], object: &[&str]| docker(&create.iter().copied().chain(labels.iter().map(String::as_str)).chain(object.iter().copied()).collect_vec(), "").map(drop);
    labelled(&["network", "create"], &[&name])?;
    labelled(&["volume", "create"], &[&name])?;
    let run = ["run", "--detach", "--init", &format!("--name={name}"), &format!("--network={name}"), &format!("--volume={name}:/data")];
    labelled(&run, &[BUSYBOX, "tail", "-f", "/dev/null"])
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DEATHS]

#[tokio::test]
async fn a_killed_test_process_or_up_takes_along_what_it_held_and_nothing_else() -> Outcome {
    const DB: Resource<RelationalDatabase, Request> = Resource::new("notes", "ZIRBANA_DB").with_request(Request { key: "db", declaration: r#"{"postgres":{}}"#, local: None });
    const WEB: AppProcess<Endpoint> = AppProcess::new("notes", "web");
    let homes = Homes::of(Checkout::new("killed").await?).await?;
    let Homes { trial, elsewhere, site } = &homes;
    let _beside = elsewhere.session_process().await?;
    let theirs = elsewhere.fixtures()?.fixture(DB).await?;
    let beside = elsewhere.objects().await?;
    let _process = trial.session_process().await?;
    let lasting = trial.fixtures()?.fixture(NOTES).await?;
    let mut observer = PgConnection::connect(&lasting.resource(DB)?.url).await?;
    let (leased, granted) = (homes.objects().await?, tenants(&mut observer).await?);
    let up = Up::start(&mut trial.engine(&["up", &site.address()])).await?;
    let running = homes.objects().await?;

    let mut dying = Holder::start(&mut trial.engine(&[]))?;
    let lost = dying.acquire(&json!({ "app": "notes" })).await?;
    let mut open = PgConnection::connect(lost.values.pointer("/resources/db/URL").and_then(Value::as_str).ok_or("a lease without its database")?).await?;
    sqlx::raw_sql("BEGIN; CREATE TABLE line (body text)").execute(&mut open).await?;
    assert_eq!([homes.objects().await? != running, tenants(&mut observer).await? != granted], [true; 2], "whether a second lease adds objects, and tenants to the server of both");
    dying.killed().await?;
    settles(async || homes.objects().await, running, "after one of two test processes was killed").await?;
    settles(async || tenants(&mut observer).await, granted, "databases and roles, one of which a connection still used").await?;
    assert_eq!(page(&up.session, site).await?, "amber", "the session beside it");

    up.killed().await?;
    settles(async || homes.objects().await, leased.clone(), "after `up` was killed").await?;
    assert_eq!(fetched(&lasting.process(WEB)?.url).await?, "amber", "the leased app beside it");

    PgConnection::connect(&theirs.url).await?.close().await?;
    theirs.release().await?;
    settles(async || homes.objects().await, &leased - &beside, "once the test of another home ended").await?;
    Ok(observer.ping().await?)
}

#[tokio::test]
async fn a_reaper_ends_what_a_killed_session_process_held_and_a_session_process_what_it_holds_once_its_reaper_is_gone() -> Outcome {
    let homes = Homes::of(Checkout::new("reaped").await?.with_reaper()).await?;
    let trial = &homes.trial;
    let clean = homes.allocate_for_strangers().await?;
    let mut process = trial.session_process().await?;
    let left = homes.allocate_for_former_engine().await?;
    let lost = trial.fixtures()?.fixture(NOTES).await?;
    let artifacts = homes.objects().await?.into_iter().filter(|(kind, _)| matches!(kind, Kind::Folder | Kind::Image)).collect::<BTreeSet<_>>();
    assert_eq!(artifacts.iter().map(|(kind, _)| *kind).dedup().collect_vec(), [Kind::Folder, Kind::Image], "what a leased app has: {artifacts:?}");
    process.kill().await?;
    assert_matches!(lost.release().await, Err(FixtureError { class: FailureClass::Retry | FailureClass::Unavailable, .. }), "a lease whose session process was killed");
    settles(async || homes.objects().await, &left | &artifacts, "what the reaper leaves").await?;

    let mut next = trial.session_process().await?;
    assert_eq!(homes.objects().await?, clean, "once the next session process runs, which ends what is left of all former ones");
    let left = homes.allocate_for_former_engine().await?;
    let lost = trial.fixtures()?.fixture(NOTES).await?;
    trial.docker.remove(&homes.reaper().await?).await?;
    settles(async || homes.objects().await, left, "after the reaper was killed").await?;
    next.wait().await?.exit_ok()?;
    assert_matches!(lost.release().await, Err(FixtureError { class: FailureClass::Retry | FailureClass::Unavailable, .. }), "a lease whose reaper was killed");
    Ok(())
}

#[tokio::test]
async fn prune_ends_what_a_session_process_without_a_reaper_left_and_the_image_of_its_deleted_checkout() -> Outcome {
    let homes = Homes::of(Checkout::new("pruned").await?).await?;
    let Homes { trial, site, .. } = &homes;
    let busybox = trial.docker.acquire(&BUSYBOX.parse()?, None).await?;
    trial.docker.tag_image(busybox.id.as_ref(), &format!("{NAMESPACE}/{}.local-elsewhere-0123456789ab/site:kept", trial.backend)).await?;
    let clean = homes.allocate_for_strangers().await?;
    let mut process = trial.session_process().await?;
    let lost = trial.fixtures()?.fixture(NOTES).await?;
    let up = Up::start(&mut trial.engine(&["up", &site.address()])).await?;
    homes.allocate_for_former_engine().await?;

    process.kill().await?;
    up.killed().await?;
    assert_matches!(lost.release().await, Err(FixtureError { class: FailureClass::Retry | FailureClass::Unavailable, .. }), "a lease whose session process was killed");
    let left = homes.objects().await?;
    let folder = format!("{NAMESPACE}/{}/", trial.project.name);
    assert!(left.iter().any(|(kind, name)| *kind == Kind::Image && name.starts_with(&folder)), "no image of the checkout outlasts its session process: {left:?}");
    fs_err::remove_dir_all(trial.root.path())?;
    trial.engine(&["prune"]).current_dir(trial.home.path()).text().await?;
    assert_eq!(homes.objects().await?, clean, "what `prune` leaves, with the image another checkout of this backend has");
    Ok(())
}

// --- [CHECKOUTS]

#[tokio::test]
async fn a_session_shares_its_checkout_with_what_outlasts_it_takes_its_image_along_and_gives_way_to_the_next() -> Outcome {
    let (trial, search) = (Checkout::new("outlasting").await?, idle_container("search"));
    let (site, search_address) = (trial.static_site("amber")?.resources("sessions", kv()), search.address().parse::<Address>()?);
    let backend = trial.backend().apps(&site);
    trial.declare(&backend.clone().local(local().containers(&search)))?;
    let _session = trial.session_process().await?;
    let (sessions, network) = (trial.sessions().await?, trial.project.network().name);
    let images = async || -> Outcome<usize> { Ok(trial.objects().await?.iter().filter(|(kind, _)| *kind == Kind::Image).count()) };

    let first = trial.up().await?;
    assert_ne!(images().await?, 0, "the image that serves");
    trial.engine(&["apply"]).refused(ExitCode::TempFail).await.map_err(|failure| format!("an apply beside the session: {failure}"))?;
    first.interrupted().await?;
    trial.closed().await?;
    let lasting = trial.docker.components().await?;
    assert_eq!(lasting.keys().collect::<Vec<_>>(), [&search_address], "what runs between sessions");
    assert!(trial.docker.network(&network).await?.is_some(), "the network of what still runs is gone");
    assert_eq!(images().await?, 0, "images between sessions");

    trial.converge().await?;
    let installed = trial.docker.components().await?;
    assert_eq!((installed.get(&search_address), installed.len()), (lasting.get(&search_address), 2), "an apply keeps the container and installs the server beside it");
    join_all(installed.values().map(|id| trial.docker.stop(id))).await.into_iter().collect::<Result<(), _>>()?;
    trial.docker.api().remove_network(&network).await?;
    trial.declare(&backend)?;
    let repaired = trial.up().await?;
    assert_eq!(page(&repaired.session, &site).await?, "amber", "a session after its network was removed");

    let ending = container(&repaired.session, &site)?.to_owned();
    let holding = LockFile::new(EngineHome::User(trial.home.path()).path(Location::CheckoutLock { project: &trial.project.name })).lock_async(Access::Exclusive).await?;
    repaired.interrupted().await?;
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
async fn a_session_runs_the_apps_beside_one_that_asks_for_sign_in_and_gives_them_the_collector() -> Outcome {
    const COLLECTOR: &str = "http://collector.example:4318";
    let trial = Checkout::new("sign-in").await?;
    let (desk, notes) = (site("desk", "open").resources("login", identity()), site("notes", "open"));
    trial.declare(&trial.backend().telemetry(telemetry(COLLECTOR)).apps([&desk, &notes]))?;
    let _session = trial.session_process().await?;
    let up = Up::open(&mut trial.engine(&["up"])).await?;
    let withheld = component(&up.session, &desk.select("web").address());
    assert_matches!(withheld, Some(Component { current: Current::Absent, update: Some(ComponentUpdate { phase: Phase::Withheld { .. }, .. }), .. }), "{:?}", up.session);
    let told = trial.docker.inside(notes.address(), r#"echo "$OTEL_EXPORTER_OTLP_ENDPOINT $OTEL_SERVICE_NAME""#).await?;
    let (collector, name) = told.split_once(' ').ok_or("two variables")?;
    assert_eq!((collector.parse::<Url>()?, name), (COLLECTOR.parse()?, "notes"), "where the app beside it reports, and as whom");
    up.interrupted().await
}
