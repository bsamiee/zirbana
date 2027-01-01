use std::collections::BTreeSet;
use std::path::PathBuf;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use redis::aio::MultiplexedConnection;
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgConnection, PgPool};
use sysexits::ExitCode;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL};
use zirbana_accounts_tests::Outcome;
use zirbana_backup::{Capture, Expiry, Subject};
use zirbana_backup_tests::{ArchiveStore, file};
use zirbana_declarations::{App, Process, ProcessRun, Schedule, Unnamed, Volume, app, backups, environment, image, kv, local, postgres, queue, volume};
use zirbana_deployment::development::cleanup::Removed;
use zirbana_deployment::requests::programs::{WorkloadHistory, WorkloadRun};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::copies::DataCopy;
use zirbana_deployment::state::record::Instance;
use zirbana_deployment::state::work::Secrets;
use zirbana_deployment::state::work::continuity::LoadStage;
use zirbana_docker::containers::State;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{NewJob, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_object_storage::servers::Engine;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::options;
use zirbana_provisioning::record::Record;
use zirbana_valkey::ADMINISTRATOR;

use crate::support::checkout::{Checkout, Up, container, revise, serving};
use crate::support::fixtures::{eventually, settles};
use crate::support::programs::{kill_on_stop, site};
use crate::support::services::{administrator, credential, recorded_port};
use crate::support::stores::{WRITER, bucket_of, call, login};
use crate::support::{BUSYBOX, Invocation};

// --- [VALUES] --------------------------------------------------------------------------

const KEYS: &str = "shop_carts";
const ROWS: &str = "shop_db";

// --- [TYPES] ---------------------------------------------------------------------------

struct Shop {
    rows: PgPool,
    carts: MultiplexedConnection,
}

impl Shop {
    const CART: &str = "shop_carts:7";
    const CHARGES: &str = "shop_charges";

    async fn of(checkout: &Checkout) -> Outcome<Self> {
        let (held, keys) = (server(checkout, ROWS).await?, server(checkout, KEYS).await?);
        let rows = options(recorded_port(&held, PORT)?, ROWS, credential(&held, ROWS)?, ROWS);
        let carts = login(recorded_port(&keys, zirbana_valkey::PORT)?, KEYS, credential(&keys, KEYS)?).await?;
        Ok(Self { rows: PgPoolOptions::new().max_connections(2).connect_lazy_with(rows), carts })
    }

    async fn filled(checkout: &Checkout, word: &str) -> Outcome<Self> {
        let shop = Self::of(checkout).await?;
        sqlx::raw_sql("CREATE TABLE invoice AS SELECT '' AS state").execute(&shop.rows).await?;
        shop.write(word).await.map(|()| shop)
    }

    async fn read(&self) -> Outcome<[Option<String>; 2]> { Ok([sqlx::query_scalar("SELECT state FROM invoice").fetch_optional(&self.rows).await?, call(&self.carts, &["GET", Self::CART]).await?]) }

    async fn write(&self, word: &str) -> Outcome {
        sqlx::query("UPDATE invoice SET state = $1").bind(word).execute(&self.rows).await?;
        Ok(call(&self.carts, &["SET", Self::CART, word]).await?)
    }

    async fn charge(&self, payer: &str) -> Outcome { Ok(Schema::default().queue(Self::CHARGES).typed().send(&self.rows, &NewJob::new(&payer)?).await.map(drop)?) }

    async fn charged(&self) -> Outcome<String> {
        let worker = Postgres::new(self.rows.clone(), Schema::default()).queue(Self::CHARGES.to_owned(), WorkerConfig::default());
        let due = work(&worker).await?;
        let payer = due.envelope().decode()?;
        due.complete(zirbana_jobs::Outcome::Completed).await?;
        worker.close().await?;
        Ok(payer)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn source(original: &Checkout) -> Outcome<&str> { Ok(original.root.path().to_str().ok_or("the folder of the original is no text")?) }

// --- [SHOP]

async fn visited(up: &Up, app: &App) -> Outcome<(String, String)> {
    let published = serving(&up.session, app)?.ports.first().ok_or("the process serves no port")?;
    let url = published.url.clone().ok_or("the process has no URL")?;
    let name = url.domain().ok_or("the URL names no host")?.to_owned();
    let browser = reqwest::Client::builder().resolve(&name, published.host).build()?;
    Ok((name, browser.get(url).send().await?.error_for_status()?.text().await?))
}

async fn server(checkout: &Checkout, share: &str) -> Outcome<Instance> {
    let servers = checkout.state().await?.services.instances;
    servers.into_values().find(|held| held.logins.contains_key(share)).ok_or_else(|| format!("no server of the checkout holds {share}").into())
}

async fn superuser(checkout: &Checkout) -> Outcome<PgConnection> {
    let held = server(checkout, ROWS).await?;
    Ok(zirbana_postgres_tests::login(recorded_port(&held, PORT)?, "postgres", administrator(&held)?, ROWS).await?)
}

async fn load(checkout: &Checkout) -> Outcome<Option<LoadStage>> { Ok(checkout.state().await?.records.values().find_map(Record::stage)) }

// --- [SCHEDULES]

fn register(state: &mut Snapshot, tick: &str, at: Timestamp) -> Outcome {
    let outputs = state.records.get_mut(&tick.parse::<Address>()?).and_then(Record::outputs_mut).ok_or("no record of the scheduled process")?;
    let Secrets::Process(Some(registration)) = &mut outputs.secrets else { return Err("the scheduled process has no registration".into()) };
    registration.registered = at;
    Ok(())
}

async fn ticks(checkout: &Checkout, tick: &str) -> Outcome<Vec<WorkloadRun>> { Ok(checkout.answer::<WorkloadHistory>(&["workload", "runs", tick]).await?.runs) }

async fn ticked(checkout: &Checkout, tick: &str) -> Outcome {
    let has_ticked = async || -> Outcome<_> { Ok(ticks(checkout, tick).await?.iter().any(|run| run.due.is_some() && !run.status.is_pending())) };
    settles(has_ticked, true, &format!("whether scheduled work of {} has run", checkout.project)).await
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn shop(page: &str) -> App { site("shop", page).resources("db", postgres()).resources("carts", kv()).resources("charges", queue(Unnamed)) }

fn journal(serve: &str, pages: &Volume) -> App {
    app("journal", image(BUSYBOX))
        .processes("web", Process::new().entry(["sh", "-c", serve]).port(8080).mounts("/srv", pages).keep(kill_on_stop()))
        .processes("tick", Process::new().entry(["true"]).run(ProcessRun::schedule(Schedule::new("* * * * *"))))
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
    let main = Shop::filled(&original, "open").await?;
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
    let (main, own) = (Shop::filled(&original, "open").await?, Shop::filled(&copy, "own").await?);
    let [open, kept] = ["open", "own"].map(|word| [Some(word.to_owned()), Some(word.to_owned())]);

    let [carts, database] = ["kv:carts", "database:db"].map(|resource| format!("{}/{resource}", app.address()));
    let stored = ArchiveStore::start(Engine::Seaweedfs).await?;
    let production = environment("production").backup(backups(bucket_of(&stored)));
    copy.declare(&copy.backend().apps([&app, &site]).environments(production))?;
    let archives = copy.repository(&stored, "sanitized");
    let (subject, keys) = (Subject { service: carts.clone(), name: "kv".to_owned() }, file(b"keys")?);
    archives.save(Capture { subject: &subject, id: Uuid::now_v7(), captured: Timestamp::now(), expiry: Expiry::Never, description: "keys", file: keys.path(), .. }).await?;
    let expiring = ["copy", source, "--replace", "--resource", &carts, "--expire", "7d"];
    for arguments in [&["copy", source][..], &expiring, &["copy", "production", "--replace", "--expire", "7d"]] {
        let told = copy.engine(arguments).envs(WRITER).refused(ExitCode::DataErr).await?;
        assert!(told.contains(&database), "{arguments:?} beside a database of its own: {told}");
    }

    let web = container(&first.session, &app)?;
    let state = async || -> Outcome<Option<State>> { Ok(docker.container(web).await?.map(|held| held.state)) };
    let copying = || copy.engine(&["copy", source, "--replace"]).start();
    let mut blocker = superuser(&original).await?;
    sqlx::raw_sql("BEGIN; LOCK TABLE jobs.inbox_position IN ROW EXCLUSIVE MODE").execute(&mut blocker).await?;
    let mut waiting = copying()?;
    waiting.until(settles(state, Some(State::Paused), "a process of the original while the copy waits for an open transaction there")).await??;
    waiting.killed().await?;
    settles(state, Some(State::Running), "that process once the copy was killed").await?;
    assert_eq!(visited(&first, &app).await?.1, "original");
    blocker.close().await?;
    assert_eq!(own.read().await?, kept, "row and key while the original was read");

    let (mut template, mut observer) = (superuser(&copy).await?, superuser(&copy).await?);
    sqlx::raw_sql("BEGIN; COMMENT ON DATABASE template0 IS 'held'").execute(&mut template).await?;
    let mut staging = copying()?;
    let creating = async || -> Outcome<_> { Ok(sqlx::query_scalar::<_, i32>(BLOCKED).fetch_optional(&mut observer).await?.ok_or("the copy creates no database")?) };
    let creator = staging.until(eventually(creating)).await??;
    staging.killed().await?;
    template.close().await?;
    let is_creating = async || -> Outcome<bool> { Ok(sqlx::query_scalar(RUNNING).bind(creator).fetch_one(&mut observer).await?) };
    settles(is_creating, false, "the session of the killed copy goes on").await?;

    let held = server(&copy, KEYS).await?;
    let keys = login(recorded_port(&held, zirbana_valkey::PORT)?, ADMINISTRATOR, administrator(&held)?).await?;
    call::<()>(&keys, &["CLIENT", "PAUSE", "600000", "WRITE"]).await?;
    let mut replacing = copying()?;
    let begun = async || -> Outcome<_> {
        let stage = load(&copy).await?;
        matches!(stage, Some(LoadStage::Loading { overwritten: 1.. })).ok_or_else(|| format!("the copy replaces nothing yet: {stage:?}"))?;
        Ok(stage)
    };
    let stage = replacing.until(eventually(begun)).await??;
    assert_eq!(own.read().await?, kept, "row and key once the copy that was killed at its database was given up, at {stage:?} of the next");
    replacing.killed().await?;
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
    eventually(async || rounds(&first).await).await?;

    let told = copy.engine(&["copy", source]).refused(ExitCode::DataErr).await?;
    assert!(told.contains(&pages), "a copy that names no volume of an original without other data: {told}");
    copy.engine(&["copy", source, "--resource", &pages]).text().await?;
    let second = copy.up().await?;
    let copied = rounds(&second).await?;
    let [before, after] = copied;
    assert!(before.abs_diff(after) <= 1, "the original wrote on while its volume was read, from round {before} to {after}");

    let an_hour_ago = Timestamp::now() - SignedDuration::from_hours(1);
    for checkout in [&original, &copy] {
        revise(&checkout.store, &literal!(Name, LOCAL), |state| register(state, &tick, an_hour_ago)).await?;
    }
    ticked(&original, &tick).await?;
    let early = ticks(&copy, &tick).await?;
    assert!(early.is_empty(), "scheduled work of the copy before anybody let it run: {early:?}");
    assert_eq!(rounds(&second).await?, copied, "the volume of the copy while the original writes on");
    second.interrupted().await?;

    let third = Up::start(&mut copy.engine(&["up", "--schedules"])).await?;
    let earlier = revise(&copy.store, &literal!(Name, LOCAL), |state| match &mut state.copy {
        Some(DataCopy { schedules: Some(from), .. }) => {
            *from -= SignedDuration::from_mins(2);
            Ok(())
        }
        other => Err(format!("no time from which scheduled work runs in {other:?}").into()),
    })
    .await;
    earlier?;
    ticked(&copy, &tick).await?;
    third.interrupted().await?;
    first.interrupted().await
}
