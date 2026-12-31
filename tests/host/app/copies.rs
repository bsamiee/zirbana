use core::{assert_matches, future::pending, pin::pin};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use bollard::models::VolumeCreateRequest;
use bollard::query_parameters::{EventsOptions, RemoveVolumeOptions};
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use redis::aio::MultiplexedConnection;
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgConnection, PgPool};
use sysexits::ExitCode;
use tokio::io::AsyncReadExt;
use tokio::process::Child;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL};
use zirbana_accounts_tests::Outcome;
use zirbana_backup::{Capture, Expiry, Repository, Store, Subject};
use zirbana_backup_tests::file;
use zirbana_declarations::{App, Process, ProcessRun, Schedule, Unnamed, Volume, app, backups, environment, image, kv, local, postgres, queue, volume};
use zirbana_deployment::development::cleanup::Removed;
use zirbana_deployment::host::progress::Current;
use zirbana_deployment::requests::workloads::{WorkloadHistory, WorkloadRun};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::copies::{DataCopy, PublishedCopy};
use zirbana_deployment::state::record::Instance;
use zirbana_deployment::state::work::Secrets;
use zirbana_deployment::state::work::continuity::LoadStage;
use zirbana_docker::containers::State;
use zirbana_docker::{Docker, Host};
use zirbana_faults::{Pause, wire};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{NewJob, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_placement::catalog::Generated;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::options;
use zirbana_provisioning::record::Record;
use zirbana_state::{Holder, Scope};
use zirbana_valkey::ADMINISTRATOR;

use crate::support::checkout::{Checkout, Up, container, serving};
use crate::support::fixtures::{settles, until};
use crate::support::programs::{kill_on_stop, site};
use crate::support::services::{credential, recorded_port, secret};
use crate::support::stores::{archive_store, call, login};
use crate::support::{BUSYBOX, Invocation, WITHIN, session_on, unique};

// --- [VALUES] --------------------------------------------------------------------------

const ROWS: &str = "shop_db";

const KEYS: &str = "shop_carts";

const CART: &str = "shop_carts:7";

const CHARGES: &str = "shop_charges";

// --- [FIXTURES] ------------------------------------------------------------------------

fn shop(page: &str) -> App { site("shop", page).resources("db", postgres()).resources("carts", kv()).resources("charges", queue(Unnamed)) }

fn source(original: &Checkout) -> Outcome<&str> { Ok(original.root.path().to_str().ok_or("the folder of the original is no text")?) }

async fn visited(up: &Up, app: &App) -> Outcome<(String, String)> {
    let published = serving(&up.session, app)?.ports.first().ok_or("the process serves no port")?;
    let url = published.url.clone().ok_or("the process has no URL")?;
    let name = url.domain().ok_or("the URL names no host")?.to_owned();
    let browser = reqwest::Client::builder().resolve(&name, published.host).build()?;
    Ok((name, browser.get(url).send().await?.error_for_status()?.text().await?))
}

async fn server(checkout: &Checkout, share: &str) -> Outcome<Instance> {
    let servers = checkout.state().await?.services.instances;
    servers.into_values().find(|held| held.share_secret(share, Generated::Password).is_some()).ok_or_else(|| format!("no server of the checkout holds {share}").into())
}

async fn rows(checkout: &Checkout) -> Outcome<PgPool> {
    let held = server(checkout, ROWS).await?;
    let database = options(recorded_port(&held, PORT)?, ROWS, credential(&held, ROWS, Generated::Password)?, ROWS);
    Ok(PgPoolOptions::new().max_connections(2).connect_lazy_with(database))
}

struct Shop {
    rows: PgPool,
    carts: MultiplexedConnection,
}

impl Shop {
    async fn of(checkout: &Checkout) -> Outcome<Self> {
        let keys = server(checkout, KEYS).await?;
        let carts = login(recorded_port(&keys, zirbana_valkey::PORT)?, KEYS, credential(&keys, KEYS, Generated::Password)?).await?;
        Ok(Self { rows: rows(checkout).await?, carts })
    }

    async fn write(&self, word: &str) -> Outcome {
        sqlx::query("UPDATE invoice SET state = $1").bind(word).execute(&self.rows).await?;
        Ok(call(&self.carts, &["SET", CART, word]).await?)
    }

    async fn read(&self) -> Outcome<[Option<String>; 2]> { Ok([sqlx::query_scalar("SELECT state FROM invoice").fetch_optional(&self.rows).await?, call(&self.carts, &["GET", CART]).await?]) }

    async fn charge(&self, payer: &str) -> Outcome { Ok(Schema::default().queue(CHARGES).typed().send(&self.rows, &NewJob::new(&payer)?).await.map(drop)?) }

    async fn charged(&self) -> Outcome<String> {
        let worker = Postgres::new(self.rows.clone(), Schema::default()).queue(CHARGES.to_owned(), WorkerConfig::default());
        let due = work(&worker).await?;
        let payer = due.envelope().decode()?;
        due.complete(zirbana_jobs::Outcome::Completed).await?;
        worker.close().await?;
        Ok(payer)
    }
}

async fn administrator(checkout: &Checkout) -> Outcome<PgConnection> {
    let held = server(checkout, ROWS).await?;
    Ok(zirbana_postgres_tests::login(recorded_port(&held, PORT)?, "postgres", secret(&held, Generated::Password)?, ROWS).await?)
}

async fn load(checkout: &Checkout) -> Outcome<Option<LoadStage>> { Ok(checkout.state().await?.records.values().find_map(Record::stage)) }

async fn under_way(copying: &mut Child) -> Outcome {
    let Some(ended) = copying.try_wait()? else { return Ok(()) };
    let mut told = String::new();
    copying.stderr.take().ok_or("the copy has no diagnostics")?.read_to_string(&mut told).await?;
    Err(format!("the copy ended before the case saw it at work: {ended}\n{told}").into())
}

// --- [SCHEDULES]

fn journal(serve: &str, pages: &Volume) -> App {
    app("journal", image(BUSYBOX))
        .processes("web", Process::new().entry(["sh", "-c", serve]).port(8080).mounts("/srv", pages).keep(kill_on_stop()))
        .processes("tick", Process::new().entry(["true"]).run(ProcessRun::schedule(Schedule::new("* * * * *"))))
}

async fn revise(checkout: &Checkout, change: impl FnOnce(&mut Snapshot) -> Outcome) -> Outcome {
    let (store, environment) = (&checkout.store, literal!(Name, LOCAL));
    let holder = Holder { user: "1000".to_owned(), host: "laptop".to_owned(), program: "zirbana".to_owned(), command: "tests".to_owned(), started: Timestamp::now() };
    let claim = until(async || Ok(store.open(&environment, Scope::everything(), &holder).await.ok()), Option::is_some).await?.ok_or("the checkout stays claimed")?;
    let revised = claim.update(change).await;
    revised.and(claim.release().await.map_err(Into::into))
}

fn register(state: &mut Snapshot, tick: &str, at: Timestamp) -> Outcome {
    let outputs = state.records.get_mut(&tick.parse::<Address>()?).and_then(Record::outputs_mut).ok_or("no record of the scheduled process")?;
    let Secrets::Process(Some(registration)) = &mut outputs.secrets else { return Err("the scheduled process has no registration".into()) };
    registration.registered = at;
    Ok(())
}

async fn ticks(checkout: &Checkout, tick: &str) -> Outcome<Vec<WorkloadRun>> { Ok(checkout.answer::<WorkloadHistory>(&["workload", "runs", tick]).await?.runs) }

async fn has_ticked(checkout: &Checkout, tick: &str) -> Outcome<bool> {
    until(async || Ok(ticks(checkout, tick).await?.iter().any(|run| run.due.is_some() && !run.status.is_pending())), |has_ended| *has_ended).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_copy_changes_its_own_data_beside_its_original_leaves_the_open_payment_there_and_goes_when_it_expires() -> Outcome {
    let original = Checkout::new("copy").await?;
    let (copy, source) = (original.beside()?, source(&original)?);
    let app = shop("copy");
    let carts = format!("{}/kv:carts", app.address());
    original.declare(&original.backend().apps(shop("original")))?;
    copy.declare(&copy.backend().apps(&app))?;
    let _session = original.session_process().await?;
    let first = original.up().await?;
    let main = Shop::of(&original).await?;
    sqlx::raw_sql("CREATE TABLE invoice AS SELECT '' AS state").execute(&main.rows).await?;
    main.write("open").await?;
    main.charge("original").await?;

    copy.engine(&["copy", source]).text().await?;
    let second = copy.up().await?;
    let ((one, main_page), (other, copied_page)) = (visited(&first, &app).await?, visited(&second, &app).await?);
    assert_ne!(one, other, "host names of the two checkouts, for which a browser keeps cookies apart");
    assert_eq!([main_page, copied_page], ["original", "copy"], "what each address answers while both serve");
    let branch = Shop::of(&copy).await?;
    let [open, paid] = ["open", "paid"].map(|word| [Some(word.to_owned()), Some(word.to_owned())]);
    assert_eq!(branch.read().await?, open, "row and key of the copy");
    branch.write("paid").await?;
    assert_eq!([main.read().await?, branch.read().await?], [open.clone(), paid], "rows and keys of both after the copy changed its own");
    branch.charge("copy").await?;
    assert_eq!([branch.charged().await?, main.charged().await?], ["copy", "original"], "the first payment each worker receives");
    drop(branch);
    second.interrupted().await?;
    copy.closed().await?;

    copy.engine(&["copy", source, "--replace", "--resource", &carts, "--expire", "1s"]).text().await?;
    let pruned = async || -> Outcome<Vec<PathBuf>> { Ok(original.answer::<Removed>(&["prune"]).await?.checkouts) };
    settles(pruned, [fs_err::canonicalize(copy.root.path())?], "checkouts whose copy has expired").await?;
    assert_eq!((copy.docker.summaries().await?, copy.docker.volumes().await?), (Vec::new(), BTreeSet::new()), "containers and volumes of the expired copy");
    assert_eq!(main.read().await?, open, "the original, whose session goes on");
    first.interrupted().await
}

#[tokio::test]
async fn a_copy_that_is_refused_or_killed_costs_its_checkout_only_what_it_had_begun_to_replace() -> Outcome {
    const BLOCKED: &str = "SELECT pid FROM pg_stat_activity WHERE cardinality(pg_blocking_pids(pid)) > 0";
    const RUNNING: &str = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE pid = $1)";
    let original = Checkout::new("killed-copy").await?;
    let (docker, copy, source) = (&original.docker, original.beside()?, source(&original)?);
    let (app, site) = (shop("copy"), site("site", "served"));
    original.declare(&original.backend().apps(shop("original")))?;
    copy.declare(&copy.backend().apps(&app))?;
    let _session = original.session_process().await?;
    let (first, installed) = tokio::join!(original.up(), copy.converge());
    installed?;
    let first = first?;
    let (main, own) = (Shop::of(&original).await?, Shop::of(&copy).await?);
    for (shop, word) in [(&main, "open"), (&own, "own")] {
        sqlx::raw_sql("CREATE TABLE invoice AS SELECT '' AS state").execute(&shop.rows).await?;
        shop.write(word).await?;
    }
    let [open, kept] = ["open", "own"].map(|word| [Some(word.to_owned()), Some(word.to_owned())]);

    let [carts, database] = ["kv:carts", "database:db"].map(|resource| format!("{}/{resource}", app.address()));
    let stored = archive_store("archives", false).await?;
    let production = environment("production").backup(backups(stored.store()));
    copy.declare(&copy.backend().apps([&app, &site]).environments(production))?;
    let archives = Repository::new(Store::s3(stored.storage, "archives".to_owned()), &format!("{}/production/sanitized/", copy.backend));
    let (subject, keys) = (Subject { service: carts.clone(), name: "kv".to_owned() }, file(b"keys")?);
    archives.save(Capture { subject: &subject, id: Uuid::now_v7(), captured: Timestamp::now(), expiry: Expiry::Never, description: "keys", file: keys.path(), .. }).await?;
    let expiring = ["copy", source, "--replace", "--resource", &carts, "--expire", "7d"];
    for arguments in [&["copy", source][..], &expiring, &["copy", "production", "--replace", "--expire", "7d"]] {
        let told = copy.engine(arguments).envs(stored.writer).refused(ExitCode::DataErr).await?;
        assert!(told.contains(&database), "{arguments:?} beside a database of its own: {told}");
    }

    let web = container(&first.session, &app)?;
    let state = async || -> Outcome<Option<State>> { Ok(docker.container(web).await?.map(|held| held.state)) };
    let copying = || copy.engine(&["copy", source, "--replace"]).spawn();
    let mut blocker = administrator(&original).await?;
    sqlx::raw_sql("BEGIN; LOCK TABLE jobs.inbox_position IN ROW EXCLUSIVE MODE").execute(&mut blocker).await?;
    let mut waiting = copying()?;
    let pausing = async || {
        under_way(&mut waiting).await?;
        state().await
    };
    settles(pausing, Some(State::Paused), "a process of the original while the copy waits for an open transaction there").await?;
    waiting.kill().await?;
    settles(state, Some(State::Running), "that process once the copy was killed").await?;
    assert_eq!(visited(&first, &app).await?.1, "original");
    blocker.close().await?;
    assert_eq!(own.read().await?, kept, "row and key while the original was read");

    let (mut template, mut observer) = (administrator(&copy).await?, administrator(&copy).await?);
    sqlx::raw_sql("BEGIN; COMMENT ON DATABASE template0 IS 'held'").execute(&mut template).await?;
    let mut staging = copying()?;
    let creating = async || -> Outcome<Option<i32>> {
        under_way(&mut staging).await?;
        Ok(sqlx::query_scalar(BLOCKED).fetch_optional(&mut observer).await?)
    };
    let creator = until(creating, Option::is_some).await?.ok_or("the copy never created a database")?;
    staging.kill().await?;
    template.close().await?;
    let is_creating = async || -> Outcome<bool> { Ok(sqlx::query_scalar(RUNNING).bind(creator).fetch_one(&mut observer).await?) };
    settles(is_creating, false, "the session of the killed copy goes on").await?;

    let held = server(&copy, KEYS).await?;
    let keys = login(recorded_port(&held, zirbana_valkey::PORT)?, ADMINISTRATOR, secret(&held, Generated::Password)?).await?;
    call::<()>(&keys, &["CLIENT", "PAUSE", "600000", "WRITE"]).await?;
    let mut replacing = copying()?;
    let begun = async || {
        under_way(&mut replacing).await?;
        load(&copy).await
    };
    let stage = until(begun, |stage| matches!(stage, Some(LoadStage::Loading { overwritten: 1.. }))).await?;
    assert_eq!(own.read().await?, kept, "row and key once the copy that was killed at its database was given up, at {stage:?} of the next");
    replacing.kill().await?;
    call::<()>(&keys, &["CLIENT", "UNPAUSE"]).await?;
    assert_eq!(load(&copy).await?, stage, "the stage at which the copy was killed");

    let alone = Up::start(&mut copy.engine(&["up", &site.address()])).await?;
    assert_eq!(load(&copy).await?, None, "the load is still open after a start of another app alone");
    alone.interrupted().await?;
    let second = copy.up().await?;
    assert_eq!(visited(&second, &app).await?.1, "copy");
    let [row, _] = kept;
    assert_eq!(Shop::of(&copy).await?.read().await?, [row, None], "row and key of the checkout whose copy was killed while it replaced the keys");
    assert_eq!(main.read().await?, open, "row and key of the original");
    second.interrupted().await?;
    first.interrupted().await
}

#[tokio::test]
async fn an_app_that_is_paused_while_docker_drops_its_events_serves_on_in_its_container() -> Outcome {
    let (trial, app) = (Checkout::new("paused").await?, site("shop", "served"));
    trial.declare(&trial.backend().apps(&app))?;
    let (socket, docker) = (trial.path("docker.sock"), trial.docker.api());
    let relay = wire::relay(&socket, trial.socket()?)?;
    let _session = session_on(trial.home.path(), &Docker::connect(Host::socket(&socket))?, false).await?;
    let mut up = Up::start(trial.engine(&["up"]).through(&socket)).await?;
    let web = container(&up.session, &app)?.to_owned();
    docker.pause_container(&web).await?;
    drop(relay);

    let (volume, pauses) = (unique("events"), HashMap::from([("container".to_owned(), vec![web.clone()]), ("event".to_owned(), vec!["pause".to_owned()])]));
    let is_kept = async || -> Outcome<bool> {
        let now = Timestamp::now();
        let until = Some(format!("{}.{:09}", now.as_second(), now.subsec_nanosecond()));
        Ok(pin!(docker.events(Some(EventsOptions { until, filters: Some(pauses.clone()), ..EventsOptions::default() }))).try_next().await?.is_some())
    };
    let dropping = async || -> Outcome {
        while is_kept().await? {
            docker.create_volume(VolumeCreateRequest { name: Some(volume.clone()), ..VolumeCreateRequest::default() }).await?;
            docker.remove_volume(&volume, None::<RemoveVolumeOptions>).await?;
        }
        Ok(())
    };
    timeout(WITHIN, dropping()).await??;

    let listing = Pause::after(1);
    fs_err::remove_file(&socket)?;
    let _relay = wire::http(&socket, trial.socket()?, &listing.point, |_, uri| uri.path().ends_with("/containers/json"))?;
    let listed = timeout(WITHIN, listing.during(pending::<()>())).await.map_err(|_| "the session and `up` never listed the containers again")??;
    docker.unpause_container(&web).await?;
    listed.resume();
    assert_eq!(visited(&up, &app).await?.1, "served");
    docker.kill_container(&web, None).await?;
    let left = up.until(|session| container(session, &app).ok() != Some(web.as_str())).await?;
    let process = app.select("web").address().parse::<Address>()?;
    let current = left.components.get(&process).map(|component| &component.current);
    assert_matches!(current, Some(Current::Exited { status: Some(137), .. }), "`up` said that the app had left its container before anybody ended it");
    up.interrupted().await
}

#[tokio::test]
async fn a_copied_checkout_has_the_volume_its_caller_named_and_lets_scheduled_work_run_only_when_told() -> Outcome {
    const SERVE: &str = "exec httpd -f -p 8080 -h /srv";
    const WRITE: &str = "head -c 64m /dev/zero > /srv/b-between; httpd -p 8080 -h /srv; round=0
while :; do round=$((round + 1)); for file in a-round c-round; do echo $round > /srv/next; mv /srv/next /srv/$file; done; sleep 0.01; done";
    let original = Checkout::new("schedules").await?;
    let (copy, source) = (original.beside()?, source(&original)?);
    let pages = volume("pages");
    let [writing, serving] = [WRITE, SERVE].map(|serve| journal(serve, &pages));
    [(&original, &writing), (&copy, &serving)].into_iter().try_for_each(|(checkout, journal)| checkout.declare(&checkout.backend().apps(journal).local(local().volumes(&pages))))?;
    let (tick, pages) = (serving.select("tick").address(), pages.address());
    let _session = original.session_process().await?;
    let first = original.up().await?;
    let rounds = async |up: &Up| -> Outcome<[u64; 2]> {
        let read = original.docker.run(container(&up.session, serving.select("web"))?, &["cat", "/srv/a-round", "/srv/c-round"]).await?;
        let [first, last] = read.lines().map(str::parse::<u64>).collect_array().ok_or_else(|| format!("two rounds, not {read:?}"))?;
        Ok([first?, last?])
    };
    until(async || Ok(rounds(&first).await.ok()), Option::is_some).await?.ok_or("the original writes nothing")?;

    let told = copy.engine(&["copy", source]).refused(ExitCode::DataErr).await?;
    assert!(told.contains(&pages), "a copy that names no volume of an original without other data: {told}");
    copy.engine(&["copy", source, "--resource", &pages]).text().await?;
    let second = copy.up().await?;
    let copied = rounds(&second).await?;
    let [before, after] = copied;
    assert!(before.abs_diff(after) <= 1, "the original wrote on while its volume was read, from round {before} to {after}");

    let an_hour_ago = Timestamp::now() - SignedDuration::from_hours(1);
    for checkout in [&original, &copy] {
        revise(checkout, |state| register(state, &tick, an_hour_ago)).await?;
    }
    assert!(has_ticked(&original, &tick).await?, "scheduled work of the original");
    let early = ticks(&copy, &tick).await?;
    assert!(early.is_empty(), "scheduled work of the copy before anybody let it run: {early:?}");
    assert_eq!(rounds(&second).await?, copied, "the volume of the copy while the original writes on");
    second.interrupted().await?;

    let third = Up::start(&mut copy.engine(&["up", "--schedules"])).await?;
    let earlier = revise(&copy, |state| match &mut state.copy {
        Some(DataCopy::Published(PublishedCopy { schedules: Some(from), .. })) => {
            *from -= SignedDuration::from_mins(2);
            Ok(())
        }
        other => Err(format!("no time from which scheduled work runs in {other:?}").into()),
    });
    earlier.await?;
    assert!(has_ticked(&copy, &tick).await?, "scheduled work of the copy once somebody let it run");
    third.interrupted().await?;
    first.interrupted().await
}
