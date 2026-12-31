use std::collections::BTreeSet;
use std::io;

use serde_json::json;
use sqlx::{Connection, PgConnection};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{
    Binding, ExternalEndpoint, ExternalEndpointFields, Process, ProcessRun, ResourceKind, app, bucket, container, expiring, image, instance, local, override_, postgres, queue, receive, secret, volume,
};
use zirbana_docker::{Docker, Host};
use zirbana_faults::wire;
use zirbana_jobs::NewJob;
use zirbana_jobs::resources::Sender;
use zirbana_leases::LeaseError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_resources::{App, AppProcess, Endpoint, ObjectStorage, QueueReceiver, RelationalDatabase, Request, Resource};

use crate::support::checkout::{Checkout, page, served};
use crate::support::fixtures::{Holder, Inventory, artifacts, settles};
use crate::support::programs::httpd;
use crate::support::{BUSYBOX, own_home, session_on};

// --- [VALUES] --------------------------------------------------------------------------

// --- [RESOURCES]

const DB: Resource<RelationalDatabase, Request> = leased("ZIRBANA_DB", "db");

const HISTORY: Resource<RelationalDatabase, Request> = leased("ZIRBANA_HISTORY", "history");

const PHOTOS: Resource<ObjectStorage, Request> = leased("ZIRBANA_PHOTOS", "photos");

const RECEIPTS: Resource<QueueReceiver, Request> = leased("ZIRBANA_RECEIPTS", "receipts");

const WEB: AppProcess<Endpoint> = AppProcess::new("site", "web");

const WORKER: AppProcess<()> = AppProcess::new("notes", "worker");

// --- [SCRIPTS]

const TABLE: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table line (place text, body text)""#;

const SEED: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "insert into line values ('seed', 'indigo')""#;

const WORK: &str = r#"
exec 3<>"/dev/tcp/$ZIRBANA_PAGES_HOST/$ZIRBANA_PAGES_PORT"
printf 'GET / HTTP/1.0\r\n\r\n' >&3
bucket=$(tail -n 1 <&3)
ledger=$(psql "$LEDGER_URL" -XAt --set=ON_ERROR_STOP=1 -c "select substring(current_database() from 'ledger.*')") || exit
psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "insert into line values ('bucket', '$bucket'), ('ledger', '$ledger')"
take="insert into line select 'job', payload::text from jobs.lease(:'queue', array[gen_random_uuid()], 1, '1 min', 'clerk') where jobs.complete(id, delivery)"
while echo "$take" | psql "$ZIRBANA_RECEIPTS_URL" -Xq --set=ON_ERROR_STOP=1 --set=queue="$ZIRBANA_RECEIPTS_NAME"; do sleep 0.2; done"#;

const SHELF: &str = r#"mkdir /tmp/page && printf %s "$ZIRBANA_PHOTOS_BUCKET" >/tmp/page/index.html && exec httpd -f -p 8080 -h /tmp/page"#;

// --- [FIXTURES] ------------------------------------------------------------------------

const fn leased<T>(variable: &'static str, key: &'static str) -> Resource<T, Request> { Resource::new("notes", variable).with_request(Request { key, declaration: "{}", local: None }) }

fn declare_shared(trial: &Checkout) -> io::Result<()> {
    let run = |shell: &str, script: &str| Process::new().entry([shell, "-c", script]);
    let (ledger_db, receipts, rows) = (postgres(), queue("receipts"), volume("rows"));
    let shelf = app("shelf", image(BUSYBOX)).resources("photos", bucket("photos")).processes("web", run("sh", SHELF).port(8080));
    let ledger = app("ledger", image(BUSYBOX)).resources("db", &ledger_db).processes("web", run("sh", "exit 1").port(8080));
    let till = app("till", image(BUSYBOX)).resources("db", postgres()).resources("receipts", &receipts);
    let notes = app("notes", image(ServiceEngine::Postgres.image().to_string()))
        .resources("db", postgres())
        .resources("history", postgres())
        .resources("photos", bucket("photos"))
        .resources("pages", &shelf)
        .resources("receipts", receive(&receipts).database("db"))
        .processes("migrate", run("sh", TABLE).run(ProcessRun::release()))
        .processes("seed", run("sh", SEED).run(ProcessRun::seed("db")))
        .processes("worker", run("bash", WORK).env("LEDGER_URL", ledger.select(&ledger_db).url()));
    let staging = ExternalEndpointFields::new().url("postgresql://ledger:indigo@staging.invalid:5432/ledger?sslmode=disable");
    let staging = Binding::endpoint(ExternalEndpoint::new(staging, "billing"));
    let overrides = [override_(&ledger).resources("db", &staging), override_(&notes).resources("history", &staging)];
    let local = local().overrides(overrides).instances(instance(ResourceKind::Postgres, "main").volume(&rows)).volumes(&rows);
    trial.declare(&trial.backend().apps([notes, shelf, ledger, till]).local(local))
}

async fn lines(database: &mut PgConnection) -> Outcome<Vec<String>> { Ok(sqlx::query_scalar("SELECT place || ' ' || body FROM line ORDER BY place, body").fetch_all(database).await?) }

async fn fetched(url: &str) -> reqwest::Result<String> { reqwest::get(url).await?.error_for_status()?.text().await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn leased_apps_run_beside_each_other_on_data_of_their_own_and_leave_nothing() -> Outcome {
    let trial = Checkout::new("leases").await?;
    declare_shared(&trial)?;
    let _session = trial.session_process().await?;
    let engine = trial.fixtures()?;
    let lease = || engine.fixture(App { name: "notes" }).into_future();
    let (mine, theirs) = tokio::join!(lease(), lease());
    let (mine, theirs) = (mine?, theirs?);
    let [bucket, other_bucket] = [mine.resource(PHOTOS)?.bucket.clone(), theirs.resource(PHOTOS)?.bucket.clone()];
    assert_eq!(mine.resource(HISTORY)?.port, mine.resource(DB)?.port, "the server of a database that `up` would take from staging");
    let held = async || -> Outcome<Inventory> { Ok(Inventory::of_backend(&trial.docker, &trial.backend).await?) };
    assert_eq!(held().await?.volumes, BTreeSet::new(), "volumes of the backend, whose servers keep the data of `up` on one");

    let (mut own, mut other) = (PgConnection::connect(&mine.resource(DB)?.url).await?, PgConnection::connect(&theirs.resource(DB)?.url).await?);
    sqlx::query("INSERT INTO line VALUES ('test', 'mine')").execute(&mut own).await?;
    let written = [format!("bucket {bucket}"), "ledger ledger_db".to_owned(), "seed indigo".to_owned(), "test mine".to_owned()];
    let beside = [format!("bucket {other_bucket}"), "ledger ledger_db".to_owned(), "seed indigo".to_owned()];
    settles(async || lines(&mut own).await, &written, "rows of the release task, the seed, the worker and the test").await?;
    settles(async || lines(&mut other).await, &beside, "rows of the other lease").await?;
    let variable = |name: &str| mine.variables().get(name).map(String::as_str).ok_or_else(|| format!("no {name} in {:?}", mine.variables()));
    assert_eq!(variable("ZIRBANA_DB_URL")?, &*mine.resource(DB)?.url, "what the reader of the app finds in the process of the test");
    assert_eq!(fetched(variable("ZIRBANA_PAGES_URL")?).await?, bucket, "what a peer of the app answers there, which has the bucket too");

    mine.process(WORKER)?.crash().await?;
    mine.resource(RECEIPTS.queue())?.send(&mut own, &NewJob::new(&29)?).await?;
    mine.process(WORKER)?.start().await?;
    let [bucket, ledger, seed, test] = written;
    let resumed = [bucket.clone(), bucket, "job 29".to_owned(), ledger.clone(), ledger, seed, test];
    settles(async || lines(&mut own).await, resumed, "after the worker came back to a job that was sent while it was down").await?;

    mine.release().await?;
    assert_eq!(lines(&mut other).await?, beside, "one lease ends without the other");
    drop(theirs);
    settles(held, Inventory::default(), "what the leases leave while the process of their test lives on").await
}

#[tokio::test]
async fn a_leased_process_stops_and_returns_at_its_address_beside_the_session_of_its_checkout() -> Outcome {
    let trial = Checkout::new("beside").await?;
    let site = trial.static_site("amber")?;
    trial.declare(&trial.backend().apps(&site))?;
    let files = || {
        let folders = ["", "public"].into_iter().map(|folder| fs_err::read_dir(trial.root.path().join(folder))).collect::<io::Result<Vec<_>>>()?;
        folders.into_iter().flatten().map(|entry| entry.map(|entry| entry.path())).collect::<io::Result<BTreeSet<_>>>()
    };
    let _session = trial.session_process().await?;
    let up = trial.up().await?;
    let present = async || -> Outcome<_> { Ok((files()?, Inventory::of_backend(&trial.docker, &trial.backend).await?, artifacts(&trial).await?)) };
    let before = present().await?;

    let lease = trial.fixtures()?.fixture(App { name: "site" }).await?;
    assert_ne!(artifacts(&trial).await?, before.2, "the image and the folder of the lease");
    let web = lease.process(WEB)?;
    assert_ne!(web.port.get(), served(&up.session, &site)?.port(), "the session has its own address");
    assert_eq!(fetched(&web.url).await?, "amber");
    assert_ne!(fetched(&format!("{}zirbana/resources.js", web.url)).await?, "", "the generated reader");
    web.stop().await?;
    assert!(fetched(&web.url).await.is_err_and(|refused| refused.status().is_none()), "{} answers for a stopped process", web.url);
    web.start().await?;
    assert_eq!(fetched(&web.url).await?, "amber", "the address stays with its process");

    drop(web);
    lease.release().await?;
    assert_eq!(present().await?, before, "files of the project with the reader that `up` wrote, what runs, and images and folders, once the lease was released");
    assert_eq!(page(&up.session, &site).await?, "amber", "the session of the checkout goes on");
    up.interrupted().await
}

#[tokio::test]
async fn a_refused_lease_says_why_leaves_nothing_and_lets_the_next_one_try_again() -> Outcome {
    let (trial, shelves) = (Checkout::new("refused").await?, volume("shelf"));
    let identity = own_home(&trial.docker, trial.home.path())?;
    let index = container("index", BUSYBOX).command(["httpd", "-f"]).port(80).lifetime(expiring("1h"));
    let apps = [
        ("till", Process::new().entry(["sh", "-c", r#"echo "$((40 + 2)) sheets"; exit 3"#])),
        ("billing", httpd("billing").env("KEY", secret("BILLING_KEY"))),
        ("shelf", httpd("shelf").mounts("/shelf", &shelves)),
        ("search", httpd("search").env("INDEX", index.url())),
    ];
    let apps = apps.map(|(name, process)| app(name, image(BUSYBOX)).processes("serve", process.port(8080)));
    trial.declare(&trial.backend().apps(apps).local(local().volumes(&shelves).containers(&index)))?;
    let socket = trial.path("docker.sock");
    let mut holder = Holder::start(trial.home.path(), trial.root.path(), &format!("unix://{}", socket.display()))?;
    let mut refusal = async |app: &str| -> Outcome<String> {
        match holder.acquire(&json!({ "app": app })).await {
            Err(LeaseError::Refused(refused)) => Ok(refused.message().to_owned()),
            other => Err(format!("{other:?} for {app}").into()),
        }
    };

    let unreached = refusal("till").await?;
    let _relay = wire::relay(&socket, trial.socket()?)?;
    let _session = session_on(trial.home.path(), &Docker::connect(Host::socket(&socket))?, false).await?;
    let ended = refusal("till").await?;
    let (shelves, index) = (shelves.address(), index.address());
    let causes = [
        (unreached, vec![socket.to_str().ok_or("the socket has no text")?]),
        (refusal("billing").await?, vec!["BILLING_KEY"]),
        (refusal("tile").await?, vec!["tile", "till"]),
        (refusal("shelf").await?, vec![shelves.as_str()]),
        (refusal("search").await?, vec![index.as_str()]),
        (ended.clone(), vec!["app:till/process:serve", "exited with status 3", "42 sheets"]),
    ];
    let unexplained = causes.iter().filter(|(message, parts)| !parts.iter().all(|part| message.contains(part))).collect::<Vec<_>>();
    assert!(unexplained.is_empty(), "refusals that leave out their cause: {unexplained:?}");
    assert!(!ended.contains("BILLING_KEY"), "a lease asks for the secrets of another app: {ended}");
    holder.leave().await?;
    settles(async || Ok(Inventory::of_home(&trial.docker, &identity).await?), Inventory::default(), "what refused leases leave").await
}
