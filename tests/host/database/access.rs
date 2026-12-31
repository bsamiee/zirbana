use core::error::Error;
use core::iter;
use core::time::Duration;
use std::collections::BTreeMap;
use std::process::Stdio;

use aws_sdk_s3::types::LifecycleExpiration;
use itertools::iproduct;
use rstest::rstest;
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgListener};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana_postgres::installation::POOLER_PORT;
use zirbana_postgres_tests::sqlstate;

use crate::support::checkout::Checkout;
use crate::support::services::{database_server, recorded_port};
use crate::support::stores::{Answer, Bucket, Tenant};
use crate::support::succeeded;

// --- [TYPES] ---------------------------------------------------------------------------

struct Connections(BTreeMap<String, String>);

impl Connections {
    async fn deployed(backend: &Checkout, apps: &[(&str, Value)]) -> Result<Self, Box<dyn Error>> {
        define(backend, (&json!([]), &SERVERS[..1]), apps, &[])?;
        backend.converge().await?;
        let mut variables = BTreeMap::new();
        for (name, _) in apps {
            fs_err::create_dir(backend.root.path().join(name))?;
            let printed = backend.engine(&["exec", &format!("app:{name}"), "--", "node", "--print", "JSON.stringify(process.env)"]).output().await?;
            let own = read::<BTreeMap<String, String>>(succeeded(printed)?.as_bytes())?;
            variables.extend(own.into_iter().filter_map(|(variable, value)| Some((format!("{}_{}", name.to_uppercase(), variable.strip_prefix("ZIRBANA_")?), value))));
        }
        Ok(Self(variables))
    }

    fn url(&self, name: &str) -> Result<&str, String> { self.0.get(name).map(String::as_str).ok_or_else(|| format!("no app has {name}: {:?}", self.0.keys())) }

    async fn answer(&self, name: &str, statement: &str) -> Result<Result<Vec<String>, String>, Box<dyn Error>> {
        match sqlx::query_scalar::<_, String>(AssertSqlSafe(statement)).fetch_all(&mut PgConnection::connect(self.url(name)?).await?).await {
            Ok(rows) => Ok(Ok(rows)),
            Err(sqlx::Error::Database(refusal)) => Ok(Err(refusal.code().ok_or("PostgreSQL refused without a SQLSTATE")?.into_owned())),
            Err(failure) => Err(failure.into()),
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

const DATABASES: [&str; 4] = ["api_archive", "api_db", "media_store", "postgres"];

const IDENTITY: &str = "SELECT session_user || '/' || current_user || '@' || current_database()";

const LOGINS: [(&str, &str, &str); 9] = [
    ("API_ARCHIVE", "api_archive", "api_archive"),
    ("API_DB", "api_db", "api_db"),
    ("API_OUTGOING", "api_db", "api_db"),
    ("API_TASKS", "api_db", "api_db"),
    ("MEDIA_INBOX", "media_store", "media_store"),
    ("MEDIA_RETURNS", "media_store", "media_store"),
    ("MEDIA_STORE", "media_store", "media_store"),
    ("NOTIFY_OUTGOING", "notify_outgoing", "media_store"),
    ("SHOP_REFUNDS", "shop_refunds", "media_store"),
];

const READERS: [(&str, &str, &str); 3] = [("API_ARCHIVE_READ", "api_archive_read", "api_archive"), ("API_DB_READ", "api_db_read", "api_db"), ("MEDIA_STORE_READ", "media_store_read", "media_store")];

const SERVERS: [(&str, &str); 3] = [("postgres", "main"), ("kv", "kv"), ("bucket", "bucket")];

fn app(name: &str, resources: &Value) -> Value { json!({ "id": format!("app:{name}"), "source": { "node": { "path": format!("./{name}") } }, "resources": resources }) }

fn marked(marks: &[&str]) -> Vec<String> { marks.iter().copied().map(str::to_owned).collect() }

fn refused(state: &str) -> Result<Vec<String>, String> { Err(state.to_owned()) }

fn define(backend: &Checkout, (self_hosted, servers): (&Value, &[(&str, &str)]), apps: &[(&str, Value)], bound: &[(&str, &str)]) -> std::io::Result<()> {
    let apps = apps.iter().map(|(name, resources)| app(name, resources)).collect::<Vec<_>>();
    let instances = servers.iter().map(|(service, name)| json!({ "service": service, "id": format!("instance:{name}") })).collect::<Vec<_>>();
    let overrides = bound.iter().map(|(app, bucket)| json!({ "app": format!("app:{app}"), "resources": { "files": { "existing": bucket } } })).collect::<Vec<_>>();
    backend.define(&json!({ "apps": apps, "local": { "selfHosted": self_hosted, "instances": instances, "overrides": overrides } }))
}

fn exchanging() -> [(&'static str, Value); 4] {
    let database = json!({ "postgres": {} });
    let sending = |queue: &str| json!({ "queue": { "name": queue } });
    let receiving = |queue: &str| json!({ "receive": { "queue": { "name": queue } } });
    [
        ("api", json!({ "archive": database, "db": database, "outgoing": { "queue": { "name": "uploads", "database": "db" } }, "tasks": { "queue": { "database": "db" } } })),
        ("media", json!({ "store": database, "inbox": receiving("uploads"), "returns": receiving("refunds") })),
        ("notify", json!({ "outgoing": sending("uploads") })),
        ("shop", json!({ "refunds": sending("refunds") })),
    ]
}

fn files(bucket: &Value) -> Value { json!({ "files": { "bucket": bucket } }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

#[tokio::test]
async fn each_app_enters_its_own_databases_alone_directly_through_the_pooler_and_as_a_reader() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new("access").await?;
    let connections = Connections::deployed(&backend, &exchanging()).await?;

    let mut entered = BTreeMap::new();
    for ((request, ..), route) in iproduct!(LOGINS, ["URL", "POOL_URL"]) {
        entered.insert((request, route), connections.answer(&format!("{request}_{route}"), IDENTITY).await?);
    }
    let own = iproduct!(LOGINS, ["URL", "POOL_URL"]).map(|((request, role, database), route)| ((request, route), Ok(marked(&[format!("{role}/{role}@{database}").as_str()]))));
    assert_eq!(entered, own.collect(), "login and database behind each direct and pooled connection");
    for (address, identity) in [("app:api/database:db", "api_db/api_db@api_db"), ("app:notify/queue:outgoing", "notify_outgoing/notify_outgoing@media_store")] {
        let mut client = backend.engine(&["connect", address]).stdin(Stdio::piped()).spawn()?;
        client.stdin.take().ok_or("`connect` has no input")?.write_all(format!("\\set QUIET on\n\\pset format unaligned\n\\pset tuples_only on\n{IDENTITY};\n").as_bytes()).await?;
        assert_eq!(succeeded(client.wait_with_output().await?)?.trim(), identity, "`connect {address}`");
    }

    let logins = LOGINS.into_iter().chain(READERS);
    let mut refusals = BTreeMap::new();
    for ((request, role, _), database) in iproduct!(logins.clone(), DATABASES) {
        let login = connections.url(&format!("{request}_URL"))?.parse::<PgConnectOptions>()?.database(database);
        refusals.insert((role, database), sqlstate(PgConnection::connect_with(&login).await)?);
    }
    let own = iproduct!(logins, DATABASES).map(|((_, role, own), database)| ((role, database), (own != database).then(|| "42501".to_owned())));
    assert_eq!(refusals, own.collect(), "refusal of each login at each database of the server");

    let [write, reading] = ["CREATE TABLE note AS SELECT 'kept' AS body", "SELECT body FROM note"];
    let answers =
        [connections.answer("API_DB_URL", write).await?, connections.answer("API_DB_READ_URL", reading).await?, connections.answer("API_DB_READ_URL", "INSERT INTO note VALUES ('astray')").await?];
    assert_eq!(answers, [Ok(marked(&[])), Ok(marked(&["kept"])), refused("25006")], "a table of the app, its rows through the reader, and a write through the reader");
    Ok(())
}

#[tokio::test]
async fn a_direct_connection_keeps_its_session_and_a_pooled_one_is_lent_to_the_next_client() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new("session").await?;
    let connections = Connections::deployed(&backend, &[("api", json!({ "db": { "postgres": {} } }))]).await?;
    let mut listener = PgListener::connect(connections.url("API_DB_URL")?).await?;
    listener.listen("ready").await?;
    let pooled = connections.url("API_DB_POOL_URL")?;
    let (mut first, mut second) = (PgConnection::connect(pooled).await?, PgConnection::connect(pooled).await?);
    let mut lent = Vec::new();
    for client in [&mut first, &mut second] {
        lent.push(sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(client).await?);
    }
    assert_eq!(lent.first(), lent.last(), "server process behind two clients of the pooler that stay connected");

    sqlx::raw_sql("NOTIFY ready, 'from the pool'").execute(&mut second).await?;
    let notified = timeout(Duration::from_secs(30), listener.recv()).await.map_err(|_| "the direct session listens no more")??;
    assert_eq!(notified.payload(), "from the pool");
    Ok(())
}

#[tokio::test]
async fn an_app_sends_and_receives_at_the_queues_it_declares_and_at_no_other() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new("queues").await?;
    let connections = Connections::deployed(&backend, &exchanging()).await?;
    let sent = |queue: &str, from: &str| format!("SELECT '{from}' FROM jobs.send('{queue}', '\"{from}\"')");
    let received = |queue: &str| format!("SELECT payload #>> '{{}}' FROM jobs.lease('{queue}', ARRAY(SELECT uuidv7() FROM generate_series(1, 10)), 5, '1 min', NULL) ORDER BY 1");
    let exchanged = [
        ("NOTIFY_OUTGOING_URL", sent("uploads", "direct"), Ok(marked(&["direct"]))),
        ("NOTIFY_OUTGOING_POOL_URL", sent("uploads", "pooled"), Ok(marked(&["pooled"]))),
        ("NOTIFY_OUTGOING_URL", sent("refunds", "astray"), refused("42501")),
        ("SHOP_REFUNDS_URL", sent("refunds", "refund"), Ok(marked(&["refund"]))),
        ("SHOP_REFUNDS_URL", sent("uploads", "astray"), refused("42501")),
        ("SHOP_REFUNDS_URL", received("refunds"), refused("42501")),
        ("API_TASKS_POOL_URL", sent("api_tasks", "task"), Ok(marked(&["task"]))),
        ("API_TASKS_URL", received("api_tasks"), Ok(marked(&["task"]))),
        ("MEDIA_INBOX_POOL_URL", received("uploads"), Ok(marked(&["direct", "pooled"]))),
        ("MEDIA_RETURNS_URL", received("refunds"), Ok(marked(&["refund"]))),
    ];
    for (connection, statement, expected) in exchanged {
        assert_eq!(connections.answer(connection, &statement).await?, expected, "{statement} through {connection}");
    }
    Ok(())
}

// --- [WITHDRAWAL]

#[rstest]
#[case::valkey_and_seaweedfs(json!([]))]
#[case::redis_and_rustfs(json!(["redis", "rustfs"]))]
#[tokio::test]
async fn an_app_that_leaves_loses_its_access_alone_and_finds_its_data_when_it_returns(#[case] self_hosted: Value) -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new("retired").await?;
    let declare = |names: &[&str]| {
        let apps = names.iter().map(|&name| (name, Tenant::resources(&json!({})))).collect::<Vec<_>>();
        define(&backend, (&self_hosted, &SERVERS), &apps, &[])
    };
    let held = |mark: &str| [Answer::Holds(mark.to_owned()), Answer::Holds(mark.to_owned()), Answer::Holds(mark.to_owned())];
    declare(&["portfolio", "shop"])?;
    backend.converge().await?;
    let state = backend.state().await?;
    let [portfolio, shop] = [Tenant::recorded(&state, "portfolio")?, Tenant::recorded(&state, "shop")?];
    portfolio.write("portfolio").await?;
    shop.write("shop").await?;
    let pooler = Some(recorded_port(database_server(&state)?, POOLER_PORT)?);
    let mut sessions = Vec::new();
    for (tenant, route) in iproduct!([&portfolio, &shop], [pooler, None]) {
        sessions.push(tenant.session(route).await?);
    }

    declare(&["shop"])?;
    backend.converge().await?;
    let mut served = Vec::new();
    for session in &mut sessions {
        served.push(sqlx::raw_sql("SELECT 1").execute(session).await.is_ok());
    }
    assert_eq!(served, [false, false, true, true], "a pooled and a direct session of the app that left, then of its neighbor");
    assert_eq!(portfolio.read().await?, [Answer::Refused, Answer::Refused, Answer::Refused], "row, key and object of the app that left, through its own logins");
    assert_eq!(sqlstate(portfolio.session(pooler).await)?.as_deref(), Some("08P01"), "a new pooled session of the app that left");
    assert_eq!(shop.read().await?, held("shop"), "row, key and object of its neighbor");

    declare(&["portfolio", "shop"])?;
    backend.converge().await?;
    assert_eq!(portfolio.read().await?, held("portfolio"), "row, key and object of the app that is back, through its former logins");
    assert_eq!(sqlstate(portfolio.session(pooler).await)?, None, "a new pooled session of the app that is back");
    Ok(())
}

// --- [BUCKETS]

#[rstest]
#[case::seaweedfs(json!([]))]
#[case::rustfs(json!(["rustfs"]))]
#[tokio::test]
async fn a_locked_bucket_keeps_its_first_contents_from_each_of_its_apps_until_its_own_lock_goes(#[case] self_hosted: Value) -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new("locks").await?;
    let (locked, kept) = (|| json!({ "lock": true }), || Err::<(), _>("PreconditionFailed".to_owned()));
    let deploy = async |portfolio: Value, shop: Value| {
        define(&backend, (&self_hosted, &SERVERS[2..]), &[("portfolio", files(&portfolio)), ("press", files(&json!({}))), ("shop", files(&shop))], &[("press", "shop-files")])?;
        backend.converge().await
    };
    deploy(locked(), locked()).await?;
    let state = backend.state().await?;
    let [portfolio, shop] = [Bucket::recorded(&state, "portfolio")?, Bucket::recorded(&state, "shop")?];
    let press = Bucket::recorded(&state, "press")?.beside(&shop);
    assert_eq!([portfolio.put("first").await, shop.put("first").await], [Ok(()), Ok(())], "a first write to each locked bucket");
    assert_eq!([portfolio.put("second").await, shop.put("second").await, press.put("second").await], [kept(), kept(), kept()], "a second one, by its owner and by another app");

    deploy(json!({ "expire": "12d" }), locked()).await?;
    assert_eq!([portfolio.put("second").await, shop.put("second").await], [Ok(()), kept()], "a bucket whose lock is gone, and the one of its neighbor");
    let rules = Bucket::administrator(&backend.docker, &state, "shop", "portfolio").await?.storage().s3().get_bucket_lifecycle_configuration().bucket(portfolio.name()).send().await?;
    assert_eq!(rules.rules().iter().map(|rule| rule.expiration().and_then(LifecycleExpiration::days)).collect::<Vec<_>>(), [Some(12)], "days until its files go");

    deploy(locked(), json!({})).await?;
    assert_eq!([portfolio.put("third").await, press.put("third").await], [kept(), Ok(())], "a bucket that is locked again, and one that opened to both of its apps");
    assert_eq!(shop.read().await?, Answer::Holds("third".to_owned()), "what the other app wrote");
    Ok(())
}

#[tokio::test]
async fn a_bucket_that_is_missing_or_closed_to_everybody_holds_back_the_apps_that_use_it_alone() -> Result<(), Box<dyn Error>> {
    const SHARED: &str = "made-elsewhere";
    let backend = Checkout::new("absent").await?;
    let deployed = async |beside: &[&str]| {
        let apps = iter::chain(["gallery", "press"], beside.iter().copied()).map(|name| (name, files(&json!({})))).collect::<Vec<_>>();
        define(&backend, (&json!([]), &SERVERS[2..]), &apps, &[("gallery", SHARED), ("press", SHARED)])?;
        let report = backend.apply().await?;
        let told = ["gallery", "press"].map(|app| report.failures.iter().filter(|failure| failure.contains(&format!("app:{app}/bucket:files"))).count());
        assert_eq!((told, report.failures.len(), report.withheld.is_empty()), ([1, 1], 2, true), "beside {beside:?}: {report:?}");
        backend.state().await
    };
    let written_twice = async |bucket: Bucket| [bucket.put("first").await, bucket.put("second").await];

    let state = deployed(&["shop"]).await?;
    assert_eq!(written_twice(Bucket::recorded(&state, "shop")?).await, [Ok(()), Ok(())], "writes of an app beside a missing bucket");

    let store = Bucket::administrator(&backend.docker, &state, "shop", "shop").await?.storage();
    store.s3().create_bucket().bucket(SHARED).send().await?;
    let closed = json!({ "Effect": "Deny", "Principal": "*", "Action": "s3:ListBucket", "Resource": format!("arn:aws:s3:::{SHARED}") });
    store.s3().put_bucket_policy().bucket(SHARED).policy(json!({ "Version": "2012-10-17", "Statement": [closed] }).to_string()).send().await?;
    let state = deployed(&["blog", "shop"]).await?;
    assert_eq!(written_twice(Bucket::recorded(&state, "blog")?).await, [Ok(()), Ok(())], "writes of a new app beside a bucket that nobody may read, the engine included");
    Ok(())
}
