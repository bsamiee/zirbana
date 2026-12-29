use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use bollard::query_parameters::ListImagesOptions;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use tokio::time::{sleep, timeout};
use zirbana_deployment::host::ownership::NAMESPACE;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_jobs::NewJob;
use zirbana_jobs::resources::Sender;
use zirbana_leases::{Lease, LeaseError};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_resources::{App, QueueReceiver, RelationalDatabase, Request, Resource};

use super::up::site;
use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::fixtures::{Holder, emptied, engine_at, gone, standing};
use crate::support::{BUSYBOX, own_home, session};

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_secs(60);

const TABLE: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table line (place text, body text)""#;
const SEED: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "insert into line values ('seed', 'indigo')""#;
const WORKER: &str = r#"
exec 3<>"/dev/tcp/$ZIRBANA_PAGES_HOST/$ZIRBANA_PAGES_PORT"
printf 'GET / HTTP/1.0\r\n\r\n' >&3
psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "insert into line values ('worker', '$(tail -n 1 <&3)')"
exec sleep infinity"#;

const CLERK: &str = r#"
take="insert into line select id::text, payload::text from jobs.lease(:'queue', array[gen_random_uuid()], 1, '1 min', 'clerk') where jobs.complete(id, delivery)"
while echo "$take" | psql "$ZIRBANA_RECEIPTS_URL" -Xq --set=ON_ERROR_STOP=1 --set=queue="$ZIRBANA_RECEIPTS_NAME"; do sleep 0.2; done"#;
const TALLY: &str = r#"
psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "insert into line values ('read', '$(psql "$NOTES_URL" -XAtc 'select current_database()')')"
exec sleep infinity"#;
const SHELF: &str = r#"mkdir /tmp/page && printf %s "$ZIRBANA_PHOTOS_BUCKET" >/tmp/page/index.html && exec httpd -f -p 8080 -h /tmp/page"#;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Values {
    resources: BTreeMap<String, BTreeMap<String, String>>,
    processes: BTreeMap<String, BTreeMap<String, String>>,
    variables: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy)]
enum Killed {
    Holder,
    SessionProcess,
}

fn source() -> Value { json!({ "image": { "reference": ServiceEngine::Postgres.image().to_string() } }) }

fn resources() -> Value { json!({ "db": { "postgres": {} }, "pages": { "process": "app:site/process:web" } }) }

fn notes(resources: &Value) -> Value {
    json!({
        "id": "app:notes", "source": source(), "resources": resources,
        "processes": {
            "migrate": { "entry": ["sh", "-c", TABLE], "run": "release" },
            "seed": { "entry": ["sh", "-c", SEED], "run": { "seed": "db" } },
            "worker": { "entry": ["bash", "-c", WORKER] }
        }
    })
}

fn hold(trial: &Checkout) -> Result<Holder, Box<dyn Error>> { Holder::spawn(trial.engine(&["internal", "hold"])?) }

fn value<'values>(values: &'values BTreeMap<String, BTreeMap<String, String>>, part: &str, field: &str) -> Result<&'values str, Box<dyn Error>> {
    values.get(part).and_then(|fields| fields.get(field)).map(String::as_str).ok_or_else(|| format!("no {field} of {part} in {values:?}").into())
}

async fn database(lease: &Lease<Values>) -> Result<PgConnection, Box<dyn Error>> { Ok(PgConnection::connect(value(&lease.values.resources, "db", "URL")?).await?) }

async fn lines(database: &mut PgConnection, count: usize) -> Result<Vec<String>, Box<dyn Error>> {
    let reading = async {
        loop {
            let lines = sqlx::query_scalar::<_, String>("SELECT place || ' ' || body FROM line ORDER BY place, body").fetch_all(&mut *database).await?;
            if lines.len() >= count {
                break Ok::<_, sqlx::Error>(lines);
            }
            sleep(Duration::from_millis(100)).await;
        }
    };
    Ok(timeout(WITHIN, reading).await.map_err(|_| format!("fewer than {count} lines"))??)
}

async fn page(url: &str) -> reqwest::Result<String> { reqwest::Client::new().get(url).timeout(WITHIN).send().await?.error_for_status()?.text().await }

async fn images(trial: &Checkout) -> Result<BTreeSet<String>, bollard::errors::Error> {
    let filters = Some(HashMap::from([("reference".to_owned(), vec![format!("{NAMESPACE}/{}.*/*", trial.backend)])]));
    let listed = trial.docker.api().list_images(Some(ListImagesOptions { filters, ..ListImagesOptions::default() })).await?;
    Ok(listed.into_iter().flat_map(|image| image.repo_tags).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn leased_apps_run_on_data_of_their_own_beside_each_other_and_the_session_of_their_checkout() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "leases")?;
    let scope = own_home(&docker, trial.home.path())?;
    trial.define(&json!({ "apps": [site(&trial, "amber")?, notes(&resources())] }))?;
    let _leases = session(trial.home.path()).await?;
    let up = trial.up().await?;
    let present = async || Ok::<_, Box<dyn Error>>((standing(&docker, &scope).await?.into_iter().collect::<BTreeSet<_>>(), images(&trial).await?, trial.running().await?));
    let before = present().await?;

    let (mut first, mut second) = (hold(&trial)?, hold(&trial)?);
    let request = json!({ "app": "notes" });
    let (mine, theirs) = tokio::join!(first.client.acquire::<Values>(&request), second.client.acquire::<Values>(&request));
    let (mine, theirs) = (mine?, theirs?);
    let (mut own, mut other) = (database(&mine).await?, database(&theirs).await?);
    assert_eq!(mine.values.processes, BTreeMap::from([("worker".to_owned(), BTreeMap::new())]), "a process without a port has no address");
    sqlx::query("INSERT INTO line VALUES ('test', 'mine')").execute(&mut own).await?;
    let written = ["seed indigo", "test mine", "worker amber"];
    assert_eq!((lines(&mut own, 3).await?, lines(&mut other, 2).await?), (written.map(str::to_owned).to_vec(), vec![written[0].to_owned(), written[2].to_owned()]), "lines of two leases");

    for operation in ["crash", "start"] {
        first.client.perform(mine.handle, &json!({ "process": "worker", "operation": operation })).await?;
    }
    assert_eq!(lines(&mut own, 4).await?.last().map(String::as_str), Some(written[2]), "the worker reached its peer and its database again");

    let web = first.client.acquire::<Values>(&json!({ "app": "site" })).await?;
    let url = value(&web.values.processes, "web", "URL")?;
    assert_eq!((page(url).await?.as_str(), value(&web.values.processes, "web", "PORT")? == up.address.port().to_string()), ("amber", false), "page and port beside {}", up.address);
    first.client.perform(web.handle, &json!({ "process": "web", "operation": "stop" })).await?;
    assert!(page(url).await.is_err_and(|refused| refused.status().is_none()), "{url} answers for a stopped process");
    first.client.perform(web.handle, &json!({ "process": "web", "operation": "start" })).await?;
    assert_eq!(page(url).await?, "amber", "the address stays with its process");

    first.client.release(mine.handle).await?;
    assert_eq!(lines(&mut other, 2).await?.len(), 2, "one lease ends without the other");
    other.close().await?;
    first.leave().await?;
    second.leave().await?;
    let restored = async {
        while present().await? != before {
            sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(WITHIN, restored).await.map_err(|_| "leases leave containers, networks, volumes or images beside the session")??;
    assert_eq!(page(&format!("http://{}/", up.address)).await?, "amber", "the session of the checkout goes on");
    up.interrupted().await
}

#[tokio::test]
async fn a_lease_asks_for_the_secrets_of_its_app_alone_and_tells_why_the_app_never_became_ready() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "refused")?;
    let scope = own_home(&docker, trial.home.path())?;
    let declared = |name: &str, script: &str, key: Value| json!({ "id": format!("app:{name}"), "source": { "image": { "reference": BUSYBOX } }, "env": key, "processes": { "serve": { "entry": ["sh", "-c", script], "port": 8080 } } });
    let keyed = json!({ "KEY": { "secret": { "name": "BILLING_KEY" } } });
    trial.define(&json!({ "apps": [declared("till", r#"echo "$((40 + 2)) sheets"; exit 3"#, json!({})), declared("billing", "exec httpd -f -p 8080", keyed)] }))?;
    let _leases = session(trial.home.path()).await?;
    let mut holder = hold(&trial)?;
    let mut refusal = async |app: &str| match timeout(WITHIN, holder.client.acquire::<Values>(&json!({ "app": app }))).await? {
        Err(LeaseError::Refused(refused)) => Ok::<_, Box<dyn Error>>(refused.message),
        other => Err(format!("{other:?} for {app}").into()),
    };
    let (ended, unset, unknown) = (refusal("till").await?, refusal("billing").await?, refusal("tile").await?);
    assert!(["app:till/process:serve", "exited 3", "42 sheets"].iter().all(|part| ended.contains(part)) && !ended.contains("BILLING_KEY"), "{ended}");
    assert!(unset.contains("BILLING_KEY"), "{unset}");
    assert!(unknown.contains("tile") && unknown.contains("till"), "{unknown}");
    holder.leave().await?;
    emptied(&docker, &scope).await
}

#[tokio::test]
async fn a_lease_has_data_of_its_own_in_place_of_a_bound_endpoint_and_one_bucket_for_all_its_apps() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "bound")?;
    own_home(&docker, trial.home.path())?;
    let photos = json!({ "bucket": { "name": "photos" } });
    let resources = json!({ "db": { "postgres": {} }, "photos": photos, "pages": { "process": "app:shelf/process:web" } });
    let web = json!({ "entry": ["sh", "-c", SHELF], "port": 8080 });
    let shelf = json!({ "id": "app:shelf", "source": { "image": { "reference": BUSYBOX } }, "resources": { "photos": photos }, "processes": { "web": web } });
    let staging = json!({ "endpoint": { "fields": { "url": "postgresql://notes:indigo@staging.invalid:5432/notes?sslmode=disable" }, "owner": "billing" } });
    trial.define(&json!({ "apps": [notes(&resources), shelf], "local": { "overrides": [{ "app": "app:notes", "resources": { "db": staging } }] } }))?;
    let _leases = session(trial.home.path()).await?;
    let mut holder = hold(&trial)?;
    let lease = holder.client.acquire::<Values>(&json!({ "app": "notes" })).await?;
    let bucket = value(&lease.values.resources, "photos", "BUCKET")?;
    let variable = |name: &str| lease.values.variables.get(name).map(String::as_str).ok_or_else(|| format!("no {name} in {:?}", lease.values.variables));
    let read = (variable("ZIRBANA_DB_URL")?, variable("ZIRBANA_PHOTOS_BUCKET")?, page(variable("ZIRBANA_PAGES_URL")?).await?);
    assert_eq!(read, (value(&lease.values.resources, "db", "URL")?, bucket, bucket.to_owned()), "what the app's own reader finds in the process of the test");
    assert_eq!(lines(&mut database(&lease).await?, 2).await?, ["seed indigo".to_owned(), format!("worker {bucket}")], "rows of the app, whose worker reads the bucket of its peer");
    holder.leave().await
}

#[tokio::test]
async fn a_leased_app_reads_the_database_of_an_app_that_stays_down() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "tally")?;
    own_home(&docker, trial.home.path())?;
    let database = json!({ "db": { "postgres": {} } });
    let web = json!({ "web": { "entry": ["sh", "-c", "exit 1"], "port": 8080 } });
    let count = json!({ "entry": ["sh", "-c", TALLY], "env": { "NOTES_URL": { "output": { "from": "app:notes/database:db", "field": "url" } } } });
    let tally = json!({ "table": { "entry": ["sh", "-c", TABLE], "run": "release" }, "count": count });
    let app = |name: &str, processes: Value| json!({ "id": format!("app:{name}"), "source": source(), "resources": database, "processes": processes });
    trial.define(&json!({ "apps": [app("notes", web), app("tally", tally)] }))?;
    let _leases = session(trial.home.path()).await?;
    let mut holder = hold(&trial)?;
    let lease = holder.client.acquire::<Values>(&json!({ "app": "tally" })).await?;
    let read = lines(&mut self::database(&lease).await?, 1).await?;
    assert!(read.iter().all(|line| line.starts_with("read ") && line.ends_with("notes_db")), "{read:?}");
    holder.leave().await
}

#[tokio::test]
async fn a_lease_serves_the_reader_of_its_app_and_writes_none_into_the_project() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "reader")?;
    own_home(&docker, trial.home.path())?;
    trial.define(&json!({ "apps": [site(&trial, "amber")?] }))?;
    let files = || {
        let folders = ["", "public"].into_iter().map(|folder| fs_err::read_dir(trial.root.path().join(folder))).collect::<io::Result<Vec<_>>>()?;
        folders.into_iter().flatten().map(|entry| entry.map(|entry| entry.path())).collect::<io::Result<BTreeSet<_>>>()
    };
    let before = files()?;
    let _leases = session(trial.home.path()).await?;
    let mut holder = hold(&trial)?;
    let lease = holder.client.acquire::<Values>(&json!({ "app": "site" })).await?;
    let reader = page(&format!("{}zirbana/resources.js", value(&lease.values.processes, "web", "URL")?)).await?;
    assert_eq!((reader.is_empty(), files()?), (false, before), "the served reader and the files of the project");
    holder.leave().await
}

#[tokio::test]
async fn a_leased_worker_does_the_job_a_test_sends_it_and_ends_when_the_test_drops_the_lease() -> Result<(), Box<dyn Error>> {
    const DB: Resource<RelationalDatabase> = Resource::new("books", "ZIRBANA_DB").with_request(Request { key: "db", declaration: r#"{"postgres":{}}"#, local: None });
    const RECEIPTS: Resource<QueueReceiver> =
        Resource::new("books", "ZIRBANA_RECEIPTS").with_request(Request { key: "receipts", declaration: r#"{"receive":{"queue":{"name":"receipts"},"database":"db"}}"#, local: None });
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "worker")?;
    let scope = own_home(&docker, trial.home.path())?;
    let app = |name: &str, receipts: Value, processes: Value| json!({ "id": format!("app:{name}"), "source": source(), "resources": { "db": { "postgres": {} }, "receipts": receipts }, "processes": processes });
    let shop = app("shop", json!({ "queue": { "name": "receipts" } }), json!({ "web": { "entry": ["sleep", "infinity"] } }));
    let clerk = json!({ "table": { "entry": ["sh", "-c", TABLE], "run": "release" }, "clerk": { "entry": ["sh", "-c", CLERK] } });
    trial.define(&json!({ "apps": [shop, app("books", json!({ "receive": { "queue": { "name": "receipts" } } }), clerk)] }))?;
    let _leases = session(trial.home.path()).await?;

    let books = engine_at(trial.home.path(), trial.root.path())?.fixture(App { name: "books" }).await?;
    let mut database = PgConnection::connect(&books.resource(DB)?.url).await?;
    let sent = books.resource(RECEIPTS.queue())?.send(&mut database, &NewJob::new(&29)?).await?;
    assert_eq!(lines(&mut database, 1).await?, [format!("{sent} 29")]);
    drop(books);
    gone(&docker, &scope, trial.backend.as_ref()).await
}

#[rstest]
#[case::holder(Killed::Holder)]
#[case::session_process(Killed::SessionProcess)]
#[tokio::test]
async fn nothing_of_a_leased_app_outlives_the_process_that_held_it(#[case] killed: Killed) -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "killed")?;
    let scope = own_home(&docker, trial.home.path())?;
    trial.define(&json!({ "apps": [site(&trial, "amber")?, notes(&resources())] }))?;
    let mut leases = session(trial.home.path()).await?;
    let mut holder = hold(&trial)?;
    let lease = holder.client.acquire::<Values>(&json!({ "app": "notes", "instance": "own" })).await?;
    lines(&mut database(&lease).await?, 2).await?;
    assert_ne!(images(&trial).await?, BTreeSet::new(), "the image of the site while it runs");
    match killed {
        Killed::Holder => holder.child.kill().await?,
        Killed::SessionProcess => leases.kill().await?,
    }
    emptied(&docker, &scope).await?;
    let ended = timeout(WITHIN, holder.child.wait()).await.map_err(|_| "the holder outlives the session process")??;
    assert!(!ended.success(), "{killed:?} killed: {ended}");

    let _next = match killed {
        Killed::Holder => leases,
        Killed::SessionProcess => session(trial.home.path()).await?,
    };
    let folder = EngineHome::User(trial.home.path()).path(Location::Checkouts);
    let discarded = async {
        while !(images(&trial).await?.is_empty() && fs_err::read_dir(&folder).map_or(0, Iterator::count) == 0) {
            sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, bollard::errors::Error>(())
    };
    Ok(timeout(WITHIN, discarded).await.map_err(|_| "images or files of the leased app stay")??)
}
