use core::error::Error;
use core::time::Duration;
use std::process::Output;

use jiff::Timestamp;
use redis::aio::MultiplexedConnection;
use redis::{AsyncTypedCommands, Client, ConnectionAddr, IntoConnectionInfo, RedisConnectionInfo};
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use sysexits::ExitCode;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana::reference::Kind;
use zirbana_backup::{Capture, Expiry, Repository, Store, Subject};
use zirbana_backup_tests::file;
use zirbana_deployment::state::record::Instance;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{NewJob, Outcome, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_placement::catalog::{Generated, REGION};
use zirbana_postgres_tests::options;

use super::up::printing;
use crate::support::checkout::{Checkout, Up, serving, whole};
use crate::support::endpoint::local_docker;
use crate::support::services::{credential, recorded_port};
use crate::support::stores::archive_store;
use crate::support::{BUSYBOX, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const WEB: &str = "app:shop/process:web";
const ROWS: &str = "shop_db";
const KEYS: &str = "shop_carts";
const CART: &str = "shop_carts:7";
const CHARGES: &str = "shop_charges";

// --- [FIXTURES] ------------------------------------------------------------------------

fn shop(page: &str) -> Value {
    let serve = format!("mkdir -p /www && printf {page} > /www/index.html && exec httpd -f -p 8080 -h /www");
    let web = json!({ "entry": ["sh", "-c", serve], "port": 8080, "keep": { "stop": { "signal": "KILL" } } });
    let resources = json!({ "db": { "postgres": {} }, "carts": { "kv": {} }, "charges": { "queue": {} } });
    json!({ "id": "app:shop", "source": { "image": { "reference": BUSYBOX } }, "resources": resources, "processes": { "web": web } })
}

async fn page(up: &Up) -> Result<(String, String), Box<dyn Error>> {
    let published = serving(&up.session, WEB)?.ports.first().ok_or("the process serves no port")?;
    let url = published.url.clone().ok_or("the process has no URL")?;
    let name = url.domain().ok_or("the URL names no host")?.to_owned();
    let browser = reqwest::Client::builder().resolve(&name, published.host).build()?;
    Ok((name, browser.get(url).send().await?.error_for_status()?.text().await?))
}

async fn server(checkout: &Checkout, login: &str) -> Result<Instance, Box<dyn Error>> {
    let servers = checkout.state().await?.services.instances;
    servers.into_values().find(|held| held.share_secret(login, Generated::Password).is_some()).ok_or_else(|| format!("no server of the checkout holds {login}").into())
}

struct Shop {
    rows: PgPool,
    carts: MultiplexedConnection,
}

impl Shop {
    async fn of(checkout: &Checkout) -> Result<Self, Box<dyn Error>> {
        let (rows, keys) = (server(checkout, ROWS).await?, server(checkout, KEYS).await?);
        let database = options(recorded_port(&rows, zirbana_postgres::installation::PORT)?, ROWS, credential(&rows, ROWS, Generated::Password)?, ROWS);
        let login = RedisConnectionInfo::default().set_username(KEYS).set_password(credential(&keys, KEYS, Generated::Password)?.expose_secret());
        let address = ConnectionAddr::Tcp("127.0.0.1".to_owned(), recorded_port(&keys, zirbana_valkey::PORT)?.get());
        let carts = Client::open(address.into_connection_info()?.set_redis_settings(login))?.get_multiplexed_async_connection().await?;
        Ok(Self { rows: PgPoolOptions::new().max_connections(2).connect_lazy_with(database), carts })
    }

    async fn write(&mut self, word: &str) -> Result<(), Box<dyn Error>> {
        sqlx::query("UPDATE invoice SET state = $1").bind(word).execute(&self.rows).await?;
        Ok(self.carts.set(CART, word).await?)
    }

    async fn read(&mut self) -> Result<[Option<String>; 2], Box<dyn Error>> { Ok([sqlx::query_scalar("SELECT state FROM invoice").fetch_optional(&self.rows).await?, self.carts.get(CART).await?]) }

    async fn charge(&self, payer: &str) -> Result<(), Box<dyn Error>> { Ok(Schema::default().send(&self.rows, CHARGES, &NewJob::new(&payer)?).await.map(drop)?) }

    async fn charged(&self) -> Result<String, Box<dyn Error>> {
        let worker = Postgres::new(self.rows.clone(), Schema::default()).queue(CHARGES.to_owned(), WorkerConfig::default());
        let due = work(&worker).await?;
        let payer = due.envelope().decode()?;
        due.complete(Outcome::Completed).await?;
        worker.close().await?;
        Ok(payer)
    }
}

async fn is_loading(checkout: &Checkout) -> Result<bool, Box<dyn Error>> {
    let records = checkout.state().await?.records;
    Ok(records.iter().any(|(address, record)| address.kind() == Kind::Order && record.open().is_some()))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_copy_serves_beside_its_original_changes_its_own_data_and_leaves_the_open_payment_there() -> Result<(), Box<dyn Error>> {
    let original = Checkout::new(&local_docker().await?, "copy")?;
    let copy = original.beside()?;
    original.define(&json!({ "apps": [shop("original")] }))?;
    copy.define(&json!({ "apps": [shop("copy")] }))?;
    let first = original.up().await?;
    let mut main = Shop::of(&original).await?;
    sqlx::raw_sql("CREATE TABLE invoice AS SELECT '' AS state").execute(&main.rows).await?;
    main.write("open").await?;
    main.charge("original").await?;

    let source = original.root.path().to_str().ok_or("the folder of the original is no text")?;
    succeeded(copy.engine(&["copy", source])?.output().await?)?;
    let second = copy.up().await?;
    let ((one, main_page), (other, copied_page)) = (page(&first).await?, page(&second).await?);
    assert_ne!(one, other, "host names of the two checkouts, for which a browser keeps cookies apart");
    assert_eq!((main_page.as_str(), copied_page.as_str()), ("original", "copy"), "what each address answers while both serve");

    let mut branch = Shop::of(&copy).await?;
    let [open, paid] = ["open", "paid"].map(|word| [Some(word.to_owned()), Some(word.to_owned())]);
    assert_eq!(branch.read().await?, open, "row and key of the copy");
    branch.write("paid").await?;
    assert_eq!((main.read().await?, branch.read().await?), (open, paid), "rows and keys of both after the copy changed its own");
    branch.charge("copy").await?;
    assert_eq!((branch.charged().await?.as_str(), main.charged().await?.as_str()), ("copy", "original"), "the first payment each worker receives");
    drop((main, branch));
    second.interrupted().await?;
    first.interrupted().await
}

#[tokio::test]
async fn a_start_of_another_app_alone_ends_a_copy_that_was_killed_while_it_loaded() -> Result<(), Box<dyn Error>> {
    let original = Checkout::new(&local_docker().await?, "killed-copy")?;
    let copy = original.beside()?;
    original.define(&json!({ "apps": [shop("original")] }))?;
    copy.define(&json!({ "apps": [shop("copy"), printing("site", "served")] }))?;
    original.converge().await?;

    let source = original.root.path().to_str().ok_or("the folder of the original is no text")?;
    let mut copying = copy.engine(&["copy", source])?.spawn()?;
    let killing = async {
        while !is_loading(&copy).await? {
            copying.try_wait()?.map_or(Ok(()), |ended| Err(format!("the copy ended before the case saw it load: {ended}")))?;
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, Box<dyn Error>>(copying.kill().await?)
    };
    timeout(Duration::from_mins(2), killing).await??;
    assert!(is_loading(&copy).await?, "the copy ended before it was killed");

    let up = Up::start(&mut copy.engine(&["up", "app:site"])?).await?;
    whole(&up.session)?;
    assert_eq!((is_loading(&copy).await?, copy.state().await?.copy), (false, None), "an open load, and a copy the checkout waits for");
    up.interrupted().await
}

#[tokio::test]
async fn a_copy_that_expires_is_refused_while_the_checkout_holds_a_database_without_an_archive() -> Result<(), Box<dyn Error>> {
    let checkout = Checkout::new(&local_docker().await?, "unarchived")?;
    let (storage, endpoint, [writer, _]) = archive_store("archives", false).await?;
    let store = json!({ "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } });
    checkout.define(&json!({ "apps": [shop("copy")], "environments": [{ "id": "environment:production", "backup": { "store": store } }] }))?;
    checkout.converge().await?;
    let archives = Repository::new(Store::s3(storage, "archives".to_owned()), format!("{}/production/sanitized/", checkout.backend));
    let (subject, keys) = (Subject { service: "app:shop/kv:carts".to_owned(), name: "kv".to_owned() }, file(b"keys")?);
    archives.save(Capture { subject: &subject, id: Uuid::now_v7(), captured: Timestamp::now(), expiry: Expiry::Never, description: "keys", file: keys.path(), .. }).await?;

    let Output { status, stderr, .. } = checkout.engine(&["copy", "production", "--replace", "--expire", "7d"])?.envs(writer).output().await?;
    let told = String::from_utf8(stderr)?;
    assert_eq!((ExitCode::try_from(status), told.contains("also holds app:shop/database:db")), (Ok(ExitCode::DataErr), true), "{told}");
    Ok(())
}
