use core::error::Error;
use std::collections::BTreeSet;
use std::io;

use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use zirbana_deployment::host::ownership::NAMESPACE;
use zirbana_docker::{Docker, Host};
use zirbana_docker_tests::Object;
use zirbana_faults::wire;
use zirbana_jobs::NewJob;
use zirbana_jobs::resources::Sender;
use zirbana_leases::LeaseError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_resources::{App, AppProcess, Endpoint, ObjectStorage, QueueReceiver, RelationalDatabase, Request, Resource};

use crate::support::checkout::{Checkout, page, serving, site, whole, with};
use crate::support::endpoint::local_docker;
use crate::support::fixtures::{Holder, Inventory, artifacts, engine_at, until};
use crate::support::{BUSYBOX, own, own_home, session_on};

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

fn apps() -> [Value; 4] {
    let (postgres, busybox) = (json!({ "image": { "reference": ServiceEngine::Postgres.image().to_string() } }), json!({ "image": { "reference": BUSYBOX } }));
    let (database, photos) = (json!({ "postgres": {} }), json!({ "bucket": { "name": "photos" } }));
    let receipts = json!({ "receive": { "queue": { "name": "receipts" }, "database": "db" } });
    let work = json!({ "entry": ["bash", "-c", WORK], "env": { "LEDGER_URL": { "output": { "from": "app:ledger/database:db", "field": "url" } } } });
    [
        json!({
            "id": "app:notes", "source": postgres,
            "resources": { "db": database, "history": database, "photos": photos, "pages": { "process": "app:shelf/process:web" }, "receipts": receipts },
            "processes": { "migrate": { "entry": ["sh", "-c", TABLE], "run": "release" }, "seed": { "entry": ["sh", "-c", SEED], "run": { "seed": "db" } }, "worker": work }
        }),
        json!({ "id": "app:shelf", "source": busybox, "resources": { "photos": photos }, "processes": { "web": { "entry": ["sh", "-c", SHELF], "port": 8080 } } }),
        json!({ "id": "app:ledger", "source": busybox, "resources": { "db": database }, "processes": { "web": { "entry": ["sh", "-c", "exit 1"], "port": 8080 } } }),
        json!({ "id": "app:till", "source": busybox, "resources": { "db": database, "receipts": { "queue": { "name": "receipts" } } } }),
    ]
}

async fn lines(database: &mut PgConnection) -> Result<Vec<String>, Box<dyn Error>> { Ok(sqlx::query_scalar("SELECT place || ' ' || body FROM line ORDER BY place, body").fetch_all(database).await?) }

async fn fetched(url: &str) -> reqwest::Result<String> { reqwest::get(url).await?.error_for_status()?.text().await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn leased_apps_run_beside_each_other_on_data_of_their_own_and_leave_nothing() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "leases")?;
    let staging = json!({ "endpoint": { "fields": { "url": "postgresql://ledger:indigo@staging.invalid:5432/ledger?sslmode=disable" }, "owner": "billing" } });
    trial.define(&json!({ "apps": apps(), "local": {
        "overrides": [{ "app": "app:ledger", "resources": { "db": staging } }, { "app": "app:notes", "resources": { "history": staging } }],
        "instances": [{ "id": "instance:main", "service": "postgres", "volume": "volume:rows" }],
        "volumes": [{ "id": "volume:rows" }]
    } }))?;
    let _session = trial.session_process().await?;
    let engine = engine_at(trial.home.path(), trial.root.path())?;
    let lease = || engine.fixture(App { name: "notes" }).into_future();
    let (mine, theirs) = tokio::join!(lease(), lease());
    let (mine, theirs) = (mine?, theirs?);
    let [bucket, other_bucket] = [mine.resource(PHOTOS)?.bucket.clone(), theirs.resource(PHOTOS)?.bucket.clone()];
    assert_eq!(mine.resource(HISTORY)?.port, mine.resource(DB)?.port, "the server of a database that `up` would take from staging");
    let held = async || Ok::<_, Box<dyn Error>>(Inventory::of_backend(&docker, &trial.backend).await?);
    assert_eq!(held().await?.volumes, BTreeSet::new(), "volumes of the backend, whose servers keep the data of `up` on one");

    let (mut own, mut other) = (PgConnection::connect(&mine.resource(DB)?.url).await?, PgConnection::connect(&theirs.resource(DB)?.url).await?);
    sqlx::query("INSERT INTO line VALUES ('test', 'mine')").execute(&mut own).await?;
    let written = [format!("bucket {bucket}"), "ledger ledger_db".to_owned(), "seed indigo".to_owned(), "test mine".to_owned()];
    let beside = [format!("bucket {other_bucket}"), "ledger ledger_db".to_owned(), "seed indigo".to_owned()];
    assert_eq!(until(async || lines(&mut own).await, |now| *now == written).await?, written, "rows of the release task, the seed, the worker and the test");
    assert_eq!(until(async || lines(&mut other).await, |now| *now == beside).await?, beside, "rows of the other lease");
    let variable = |name: &str| mine.variables().get(name).map(String::as_str).ok_or_else(|| format!("no {name} in {:?}", mine.variables()));
    assert_eq!(variable("ZIRBANA_DB_URL")?, &*mine.resource(DB)?.url, "what the reader of the app finds in the process of the test");
    assert_eq!(fetched(variable("ZIRBANA_PAGES_URL")?).await?, bucket, "what a peer of the app answers there, which has the bucket too");

    mine.process(WORKER)?.crash().await?;
    mine.resource(RECEIPTS.queue())?.send(&mut own, &NewJob::new(&29)?).await?;
    mine.process(WORKER)?.start().await?;
    let [bucket, ledger, seed, test] = written;
    let resumed = [bucket.clone(), bucket, "job 29".to_owned(), ledger.clone(), ledger, seed, test];
    assert_eq!(until(async || lines(&mut own).await, |now| *now == resumed).await?, resumed, "after the worker came back to a job that was sent while it was down");

    mine.release().await?;
    assert_eq!(lines(&mut other).await?, beside, "one lease ends without the other");
    drop(theirs);
    let nothing = Inventory::default();
    assert_eq!(until(held, |now| *now == nothing).await?, nothing, "what the leases leave while the process of their test lives on");
    Ok(())
}

#[tokio::test]
async fn a_leased_process_stops_and_returns_at_its_address_beside_the_session_of_its_checkout() -> Result<(), Box<dyn Error>> {
    const SITE: &str = "app:site/process:web";
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "beside")?;
    own(&docker, &[Object::Image(&format!("{NAMESPACE}/{}.*/*", trial.backend))])?;
    trial.define(&json!({ "apps": [site(&trial, "amber")?] }))?;
    let files = || {
        let folders = ["", "public"].into_iter().map(|folder| fs_err::read_dir(trial.root.path().join(folder))).collect::<io::Result<Vec<_>>>()?;
        folders.into_iter().flatten().map(|entry| entry.map(|entry| entry.path())).collect::<io::Result<BTreeSet<_>>>()
    };
    let _session = trial.session_process().await?;
    let up = trial.up().await?;
    whole(&up.session)?;
    let written = files()?;
    let (running, built) = (Inventory::of_backend(&docker, &trial.backend).await?, artifacts(&trial).await?);

    let lease = engine_at(trial.home.path(), trial.root.path())?.fixture(App { name: "site" }).await?;
    assert_ne!(artifacts(&trial).await?, built, "the image and the folder of the lease");
    let web = lease.process(WEB)?;
    let port = serving(&up.session, SITE)?.ports.first().ok_or("the session serves no port")?.host.port();
    assert_ne!(web.port.get(), port, "the session has its own address");
    assert_eq!(fetched(&web.url).await?, "amber");
    assert_ne!(fetched(&format!("{}zirbana/resources.js", web.url)).await?, "", "the generated reader");
    web.stop().await?;
    assert!(fetched(&web.url).await.is_err_and(|refused| refused.status().is_none()), "{} answers for a stopped process", web.url);
    web.start().await?;
    assert_eq!(fetched(&web.url).await?, "amber", "the address stays with its process");
    assert_eq!(page(&up.session, SITE).await?, "amber", "the session beside it");

    drop(web);
    lease.release().await?;
    assert_eq!(Inventory::of_backend(&docker, &trial.backend).await?, running, "what runs once the lease was released");
    assert_eq!(artifacts(&trial).await?, built, "images and folders once the lease was released");
    assert_eq!(files()?, written, "files of the project, among them the reader that `up` wrote");
    assert_eq!(page(&up.session, SITE).await?, "amber", "the session of the checkout goes on");
    up.interrupted().await
}

#[tokio::test]
async fn a_refused_lease_says_why_leaves_nothing_and_lets_the_next_one_try_again() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "refused")?;
    let identity = own_home(&docker, trial.home.path())?;
    let app = |name: &str, process: &Value| {
        let serve = with(json!({ "entry": ["httpd", "-f", "-p", "8080"], "port": 8080 }), process);
        json!({ "id": format!("app:{name}"), "source": { "image": { "reference": BUSYBOX } }, "processes": { "serve": serve } })
    };
    let apps = [
        app("till", &json!({ "entry": ["sh", "-c", r#"echo "$((40 + 2)) sheets"; exit 3"#] })),
        app("billing", &json!({ "env": { "KEY": { "secret": { "name": "BILLING_KEY" } } } })),
        app("shelf", &json!({ "mounts": { "/shelf": "volume:shelf" } })),
        app("search", &json!({ "env": { "INDEX": { "output": { "from": "container:index", "field": "url" } } } })),
    ];
    let index = json!({ "id": "container:index", "image": BUSYBOX, "command": ["httpd", "-f"], "port": 80, "lifetime": { "expiring": { "time": "1h" } } });
    trial.define(&json!({ "apps": apps, "local": { "volumes": [{ "id": "volume:shelf" }], "containers": [index] } }))?;
    let socket = trial.home.path().join("docker.sock");
    let endpoint = format!("unix://{}", socket.display());
    let mut holder = Holder::start(trial.home.path(), trial.root.path(), &endpoint)?;
    let mut refusal = async |app: &str| match holder.acquire(&json!({ "app": app })).await {
        Err(LeaseError::Refused(refused)) => Ok::<_, Box<dyn Error>>(refused.message),
        other => Err(format!("{other:?} for {app}").into()),
    };

    let unreached = refusal("till").await?;
    let _relay = wire::relay(&socket, docker.host().local_socket().ok_or("the engine has no local socket")?)?;
    let _session = session_on(trial.home.path(), &Docker::connect(Host::socket(&socket))?, false).await?;
    let (ended, unset, unknown) = (refusal("till").await?, refusal("billing").await?, refusal("tile").await?);
    let (stored, expiring) = (refusal("shelf").await?, refusal("search").await?);
    let causes = [
        (&unreached, vec![socket.to_str().ok_or("the socket has no text")?]),
        (&ended, vec!["app:till/process:serve", "exited with status 3", "42 sheets"]),
        (&unset, vec!["BILLING_KEY"]),
        (&unknown, vec!["tile", "till"]),
        (&stored, vec!["volume:shelf"]),
        (&expiring, vec!["container:index"]),
    ];
    let unexplained = causes.into_iter().filter(|(message, parts)| !parts.iter().all(|part| message.contains(part))).collect::<Vec<_>>();
    assert!(unexplained.is_empty(), "refusals that leave out their cause: {unexplained:?}");
    assert!(!ended.contains("BILLING_KEY"), "a lease asks for the secrets of another app: {ended}");
    holder.leave().await?;
    assert_eq!(until(async || Ok(Inventory::of_home(&docker, &identity).await?), |now| *now == Inventory::default()).await?, Inventory::default());
    Ok(())
}
