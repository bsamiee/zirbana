use core::error::Error;

use bollard::models::ExecConfig;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use redis::aio::MultiplexedConnection;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgConnection, PgPool};
use sysexits::ExitCode;
use tokio::io::AsyncReadExt;
use tokio::process::Child;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_backup::{Capture, Expiry, Repository, Store, Subject};
use zirbana_backup_tests::file;
use zirbana_deployment::development::cleanup::Removed;
use zirbana_deployment::requests::workloads::{WorkloadHistory, WorkloadRun};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::copies::{DataCopy, PublishedCopy};
use zirbana_deployment::state::record::Instance;
use zirbana_deployment::state::work::continuity::LoadStage;
use zirbana_docker::containers::State;
use zirbana_docker::containers::exec::Limits;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{NewJob, Outcome, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_object_storage::REGION;
use zirbana_placement::catalog::Generated;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::options;
use zirbana_provisioning::record::Record;
use zirbana_state::{Holder, Scope};
use zirbana_valkey::ADMINISTRATOR;

use crate::support::checkout::{Checkout, Up, printing, serving, whole};
use crate::support::endpoint::local_docker;
use crate::support::fixtures::until;
use crate::support::services::{credential, recorded_port, secret};
use crate::support::stores::{archive_store, call, login};
use crate::support::{BUSYBOX, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const WEB: &str = "app:shop/process:web";

const ROWS: &str = "shop_db";

const KEYS: &str = "shop_carts";

const CART: &str = "shop_carts:7";

const CHARGES: &str = "shop_charges";

const TICK: &str = "app:journal/process:tick";

const PAGES: &str = "volume:pages";

// --- [FIXTURES] ------------------------------------------------------------------------

fn shop(page: &str) -> Value {
    let serve = format!("mkdir -p /www && printf {page} > /www/index.html && exec httpd -f -p 8080 -h /www");
    let web = json!({ "entry": ["sh", "-c", serve], "port": 8080, "keep": { "stop": { "signal": "KILL" } } });
    let resources = json!({ "db": { "postgres": {} }, "carts": { "kv": {} }, "charges": { "queue": {} } });
    json!({ "id": "app:shop", "source": { "image": { "reference": BUSYBOX } }, "resources": resources, "processes": { "web": web } })
}

async fn visited(up: &Up) -> Result<(String, String), Box<dyn Error>> {
    let published = serving(&up.session, WEB)?.ports.first().ok_or("the process serves no port")?;
    let url = published.url.clone().ok_or("the process has no URL")?;
    let name = url.domain().ok_or("the URL names no host")?.to_owned();
    let browser = reqwest::Client::builder().resolve(&name, published.host).build()?;
    Ok((name, browser.get(url).send().await?.error_for_status()?.text().await?))
}

async fn server(checkout: &Checkout, share: &str) -> Result<Instance, Box<dyn Error>> {
    let servers = checkout.state().await?.services.instances;
    servers.into_values().find(|held| held.share_secret(share, Generated::Password).is_some()).ok_or_else(|| format!("no server of the checkout holds {share}").into())
}

async fn rows(checkout: &Checkout) -> Result<PgPool, Box<dyn Error>> {
    let held = server(checkout, ROWS).await?;
    let database = options(recorded_port(&held, PORT)?, ROWS, credential(&held, ROWS, Generated::Password)?, ROWS);
    Ok(PgPoolOptions::new().max_connections(2).connect_lazy_with(database))
}

struct Shop {
    rows: PgPool,
    carts: MultiplexedConnection,
}

impl Shop {
    async fn of(checkout: &Checkout) -> Result<Self, Box<dyn Error>> {
        let keys = server(checkout, KEYS).await?;
        let carts = login(recorded_port(&keys, zirbana_valkey::PORT)?, KEYS, credential(&keys, KEYS, Generated::Password)?).await?;
        Ok(Self { rows: rows(checkout).await?, carts })
    }

    async fn write(&self, word: &str) -> Result<(), Box<dyn Error>> {
        sqlx::query("UPDATE invoice SET state = $1").bind(word).execute(&self.rows).await?;
        Ok(call(&self.carts, &["SET", CART, word]).await?)
    }

    async fn read(&self) -> Result<[Option<String>; 2], Box<dyn Error>> {
        Ok([sqlx::query_scalar("SELECT state FROM invoice").fetch_optional(&self.rows).await?, call(&self.carts, &["GET", CART]).await?])
    }

    async fn charge(&self, payer: &str) -> Result<(), Box<dyn Error>> { Ok(Schema::default().queue(CHARGES).typed().send(&self.rows, &NewJob::new(&payer)?).await.map(drop)?) }

    async fn charged(&self) -> Result<String, Box<dyn Error>> {
        let worker = Postgres::new(self.rows.clone(), Schema::default()).queue(CHARGES.to_owned(), WorkerConfig::default());
        let due = work(&worker).await?;
        let payer = due.envelope().decode()?;
        due.complete(Outcome::Completed).await?;
        worker.close().await?;
        Ok(payer)
    }
}

async fn administrator(checkout: &Checkout) -> Result<PgConnection, Box<dyn Error>> {
    let held = server(checkout, ROWS).await?;
    Ok(zirbana_postgres_tests::login(recorded_port(&held, PORT)?, "postgres", secret(&held, Generated::Password)?, ROWS).await?)
}

async fn load(checkout: &Checkout) -> Result<Option<LoadStage>, Box<dyn Error>> { Ok(checkout.state().await?.records.values().find_map(Record::stage)) }

async fn under_way(copying: &mut Child) -> Result<(), Box<dyn Error>> {
    let Some(ended) = copying.try_wait()? else { return Ok(()) };
    let mut told = String::new();
    copying.stderr.take().ok_or("the copy has no diagnostics")?.read_to_string(&mut told).await?;
    Err(format!("the copy ended before the case saw it at work: {ended}\n{told}").into())
}

// --- [SCHEDULES]

fn journal(serve: &str) -> Value {
    let web = json!({ "entry": ["sh", "-c", serve], "port": 8080, "mounts": { "/srv": PAGES }, "keep": { "stop": { "signal": "KILL" } } });
    let tick = json!({ "entry": ["true"], "run": { "schedule": { "cron": "* * * * *" } } });
    let app = json!({ "id": "app:journal", "source": { "image": { "reference": BUSYBOX } }, "processes": { "web": web, "tick": tick } });
    json!({ "apps": [app], "local": { "volumes": [{ "id": PAGES }] } })
}

async fn revise(checkout: &Checkout, change: impl FnOnce(&mut Snapshot) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let (store, environment) = (checkout.store(), literal!(Name, "local"));
    let holder = Holder { user: "1000".to_owned(), host: "laptop".to_owned(), program: "zirbana".to_owned(), command: "tests".to_owned(), started: Timestamp::now() };
    let claim = until(async || Ok(store.open(&environment, Scope::everything(), &holder).await.ok()), Option::is_some).await?.ok_or("the checkout stays claimed")?;
    let revised = claim.update(change).await;
    revised.and(claim.release().await.map_err(Into::into))
}

fn register(state: &mut Snapshot, at: Timestamp) -> Result<(), Box<dyn Error>> {
    let record = state.records.get_mut(&TICK.parse::<Address>()?).ok_or("no record of the scheduled process")?;
    let mut stored = serde_json::to_value(&*record)?;
    *stored.pointer_mut("/current/outcome/result/Ok/secrets/process/registration/registered").ok_or("no registered command")? = json!(at);
    *record = zirbana::decoding::read(&serde_json::to_vec(&stored)?)?;
    Ok(())
}

async fn ticks(checkout: &Checkout) -> Result<Vec<WorkloadRun>, Box<dyn Error>> {
    let told = succeeded(checkout.engine(&["workload", "runs", TICK, "--json"])?.output().await?)?;
    Ok(zirbana::decoding::read::<WorkloadHistory>(told.as_bytes())?.runs)
}

async fn has_ticked(checkout: &Checkout) -> Result<bool, Box<dyn Error>> {
    until(async || Ok(ticks(checkout).await?.iter().any(|run| run.due.is_some() && !run.status.is_pending())), |has_ended| *has_ended).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_copy_changes_its_own_data_beside_its_original_leaves_the_open_payment_there_and_goes_when_it_expires() -> Result<(), Box<dyn Error>> {
    let original = Checkout::new(&local_docker().await?, "copy")?;
    let copy = original.beside()?;
    original.define(&json!({ "apps": [shop("original")] }))?;
    copy.define(&json!({ "apps": [shop("copy")] }))?;
    let _session = original.session_process().await?;
    let first = original.up().await?;
    whole(&first.session)?;
    let main = Shop::of(&original).await?;
    sqlx::raw_sql("CREATE TABLE invoice AS SELECT '' AS state").execute(&main.rows).await?;
    main.write("open").await?;
    main.charge("original").await?;

    let source = original.root.path().to_str().ok_or("the folder of the original is no text")?;
    succeeded(copy.engine(&["copy", source])?.output().await?)?;
    let second = copy.up().await?;
    whole(&second.session)?;
    let ((one, main_page), (other, copied_page)) = (visited(&first).await?, visited(&second).await?);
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

    succeeded(copy.engine(&["copy", source, "--replace", "--resource", "app:shop/kv:carts", "--expire", "1s"])?.output().await?)?;
    let pruned = async || {
        let told = succeeded(original.engine(&["prune", "--json"])?.output().await?)?;
        Ok::<_, Box<dyn Error>>(zirbana::decoding::read::<Removed>(told.as_bytes())?.checkouts)
    };
    let folder = fs_err::canonicalize(copy.root.path())?;
    assert_eq!(until(pruned, |removed| !removed.is_empty()).await?, [folder], "checkouts whose copy has expired");
    let left = copy.docker.project_containers(&copy.project).await?;
    let (volumes, _) = copy.docker.volume_inventory([("name".to_owned(), vec![copy.project.container_name("")])].into()).await?;
    assert_eq!((left, volumes), (Vec::new(), Vec::new()), "containers and volumes of the expired copy");
    assert_eq!(main.read().await?, open, "the original, whose session goes on");
    first.interrupted().await
}

#[tokio::test]
async fn a_copy_that_is_refused_or_killed_costs_its_checkout_only_what_it_had_begun_to_replace() -> Result<(), Box<dyn Error>> {
    const DATABASE: &str = "app:shop/database:db";
    const BLOCKED: &str = "SELECT pid FROM pg_stat_activity WHERE cardinality(pg_blocking_pids(pid)) > 0";
    const RUNNING: &str = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE pid = $1)";
    let docker = local_docker().await?;
    let original = Checkout::new(&docker, "killed-copy")?;
    let copy = original.beside()?;
    original.define(&json!({ "apps": [shop("original")] }))?;
    copy.define(&json!({ "apps": [shop("copy")] }))?;
    let _session = original.session_process().await?;
    let (first, installed) = tokio::join!(original.up(), copy.converge());
    if let Err(failure) = installed {
        let unit = copy.project.container_name("main-app-shop-db");
        let held = docker.container(&unit).await?.ok_or_else(|| format!("{failure}\n{unit} is gone"))?;
        let (ports, log) = (held.inspection.network_settings.and_then(|network| network.ports), docker.tail_logs(&unit, 80, Limits { .. }).await?);
        return Err(format!("{failure}\n{unit} started at {:?} after {} restarts, ended at {:?} and publishes {ports:?}\n{log}", held.started, held.restarts, held.finished).into());
    }
    let first = first?;
    whole(&first.session)?;
    let (main, own) = (Shop::of(&original).await?, Shop::of(&copy).await?);
    for (shop, word) in [(&main, "open"), (&own, "own")] {
        sqlx::raw_sql("CREATE TABLE invoice AS SELECT '' AS state").execute(&shop.rows).await?;
        shop.write(word).await?;
    }
    let [open, kept] = ["open", "own"].map(|word| [Some(word.to_owned()), Some(word.to_owned())]);

    let (storage, endpoint, [writer, _]) = archive_store("archives", false).await?;
    let store = json!({ "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } });
    copy.define(&json!({ "apps": [shop("copy"), printing("site", "served")], "environments": [{ "id": "environment:production", "backup": { "store": store } }] }))?;
    let archives = Repository::new(Store::s3(storage, "archives".to_owned()), &format!("{}/production/sanitized/", copy.backend));
    let (subject, keys) = (Subject { service: "app:shop/kv:carts".to_owned(), name: "kv".to_owned() }, file(b"keys")?);
    archives.save(Capture { subject: &subject, id: Uuid::now_v7(), captured: Timestamp::now(), expiry: Expiry::Never, description: "keys", file: keys.path(), .. }).await?;
    let source = original.root.path().to_str().ok_or("the folder of the original is no text")?;
    let expiring = ["copy", source, "--replace", "--resource", "app:shop/kv:carts", "--expire", "7d"];
    for arguments in [&["copy", source][..], &expiring, &["copy", "production", "--replace", "--expire", "7d"]] {
        let refused = copy.engine(arguments)?.envs(writer).output().await?;
        let told = String::from_utf8(refused.stderr)?;
        assert_eq!((ExitCode::try_from(refused.status), told.contains(DATABASE)), (Ok(ExitCode::DataErr), true), "{arguments:?} beside a database of its own: {told}");
    }

    let web = serving(&first.session, WEB)?.container.clone().ok_or("the session names no container")?;
    let state = async || Ok::<_, Box<dyn Error>>(docker.container(&web).await?.map(|held| held.state));
    let copying = || copy.engine(&["copy", source, "--replace"])?.spawn();
    let mut blocker = administrator(&original).await?;
    sqlx::raw_sql("BEGIN; LOCK TABLE jobs.inbox_position IN ROW EXCLUSIVE MODE").execute(&mut blocker).await?;
    let mut waiting = copying()?;
    let pausing = async || {
        under_way(&mut waiting).await?;
        state().await
    };
    let (paused, running) = (Some(State::Paused), Some(State::Running));
    assert_eq!(until(pausing, |now| *now == paused).await?, paused, "a process of the original while the copy waits for an open transaction there");
    waiting.kill().await?;
    assert_eq!(until(state, |now| *now == running).await?, running, "that process once the copy was killed");
    assert_eq!(visited(&first).await?.1, "original");
    blocker.close().await?;
    assert_eq!(own.read().await?, kept, "row and key while the original was read");

    let (mut template, mut observer) = (administrator(&copy).await?, administrator(&copy).await?);
    sqlx::raw_sql("BEGIN; COMMENT ON DATABASE template0 IS 'held'").execute(&mut template).await?;
    let mut staging = copying()?;
    let creating = async || {
        under_way(&mut staging).await?;
        Ok::<_, Box<dyn Error>>(sqlx::query_scalar::<_, i32>(BLOCKED).fetch_optional(&mut observer).await?)
    };
    let creator = until(creating, Option::is_some).await?.ok_or("the copy never created a database")?;
    staging.kill().await?;
    template.close().await?;
    let is_creating = async || Ok::<_, Box<dyn Error>>(sqlx::query_scalar::<_, bool>(RUNNING).bind(creator).fetch_one(&mut observer).await?);
    assert!(!until(is_creating, |is_creating| !is_creating).await?, "the session of the killed copy goes on");

    let held = server(&copy, KEYS).await?;
    let carts = login(recorded_port(&held, zirbana_valkey::PORT)?, ADMINISTRATOR, secret(&held, Generated::Password)?).await?;
    call::<()>(&carts, &["CLIENT", "PAUSE", "600000", "WRITE"]).await?;
    let mut replacing = copying()?;
    let begun = async || {
        under_way(&mut replacing).await?;
        load(&copy).await
    };
    let stage = until(begun, |stage| matches!(stage, Some(LoadStage::Loading { written }) if !written.is_empty())).await?;
    assert_eq!(own.read().await?, kept, "row and key once the copy that was killed at its database was given up, at {stage:?} of the next");
    replacing.kill().await?;
    call::<()>(&carts, &["CLIENT", "UNPAUSE"]).await?;
    assert_eq!(load(&copy).await?, stage, "the stage at which the copy was killed");

    let alone = Up::start(&mut copy.engine(&["up", "app:site"])?).await?;
    whole(&alone.session)?;
    assert_eq!(load(&copy).await?, None, "the load is still open after a start of another app alone");
    alone.interrupted().await?;
    let second = copy.up().await?;
    whole(&second.session)?;
    assert_eq!(visited(&second).await?.1, "copy");
    let [row, _] = kept;
    assert_eq!(Shop::of(&copy).await?.read().await?, [row, None], "row and key of the checkout whose copy was killed while it replaced the keys");
    assert_eq!(main.read().await?, open, "row and key of the original");
    second.interrupted().await?;
    first.interrupted().await
}

#[tokio::test]
async fn a_copied_checkout_has_the_volume_its_caller_named_and_lets_scheduled_work_run_only_when_told() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = "exec httpd -f -p 8080 -h /srv";
    const WRITE: &str = "head -c 64m /dev/zero > /srv/b-between; httpd -p 8080 -h /srv; round=0
while :; do round=$((round + 1)); for file in a-round c-round; do echo $round > /srv/next; mv /srv/next /srv/$file; done; sleep 0.01; done";
    let original = Checkout::new(&local_docker().await?, "schedules")?;
    let copy = original.beside()?;
    original.define(&journal(WRITE))?;
    copy.define(&journal(SERVE))?;
    let _session = original.session_process().await?;
    let first = original.up().await?;
    whole(&first.session)?;
    let rounds = async |up: &Up| {
        let container = serving(&up.session, "app:journal/process:web")?.container.as_deref().ok_or("the session names no container")?;
        let reading = ExecConfig { cmd: Some(["cat", "/srv/a-round", "/srv/c-round"].map(str::to_owned).into()), ..ExecConfig::default() };
        let read = String::from_utf8(original.docker.output(container, reading).await?)?;
        let [first, last] = read.lines().map(str::parse::<u64>).collect_array().ok_or_else(|| format!("two rounds, not {read:?}"))?;
        Ok::<_, Box<dyn Error>>([first?, last?])
    };
    until(async || Ok(rounds(&first).await.ok()), Option::is_some).await?.ok_or("the original writes nothing")?;

    let source = original.root.path().to_str().ok_or("the folder of the original is no text")?;
    let unnamed = copy.engine(&["copy", source])?.output().await?;
    let told = String::from_utf8(unnamed.stderr)?;
    assert_eq!((ExitCode::try_from(unnamed.status), told.contains(PAGES)), (Ok(ExitCode::DataErr), true), "a copy that names no volume of an original without other data: {told}");
    succeeded(copy.engine(&["copy", source, "--resource", PAGES])?.output().await?)?;
    let second = copy.up().await?;
    whole(&second.session)?;
    let copied = rounds(&second).await?;
    let [before, after] = copied;
    assert!(before.abs_diff(after) <= 1, "the original wrote on while its volume was read, from round {before} to {after}");

    let an_hour_ago = Timestamp::now() - SignedDuration::from_hours(1);
    for checkout in [&original, &copy] {
        revise(checkout, |state| register(state, an_hour_ago)).await?;
    }
    assert!(has_ticked(&original).await?, "scheduled work of the original");
    let early = ticks(&copy).await?;
    assert!(early.is_empty(), "scheduled work of the copy before anybody let it run: {early:?}");
    assert_eq!(rounds(&second).await?, copied, "the volume of the copy while the original writes on");
    second.interrupted().await?;

    let third = Up::start(&mut copy.engine(&["up", "--schedules"])?).await?;
    whole(&third.session)?;
    let earlier = revise(&copy, |state| match &mut state.copy {
        Some(DataCopy::Published(PublishedCopy { schedules: Some(from), .. })) => {
            *from -= SignedDuration::from_mins(2);
            Ok(())
        }
        other => Err(format!("no time from which scheduled work runs in {other:?}").into()),
    });
    earlier.await?;
    assert!(has_ticked(&copy).await?, "scheduled work of the copy once somebody let it run");
    third.interrupted().await?;
    first.interrupted().await
}
