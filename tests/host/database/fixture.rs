use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{Builder, Credentials, Region, retry::RetryConfig};
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::primitives::ByteStream;
use bollard::models::ExecConfig;
use futures::future::join_all;
use itertools::Itertools;
use redis::aio::MultiplexedConnection;
use rstest::rstest;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_deployment::development::sessions::{SessionProcess, Status};
use zirbana_docker::{Docker, Host};
use zirbana_faults::{Pause, wire};
use zirbana_fixtures::{Container, Engine, FixtureError};
use zirbana_jobs::resources::{Receiver, Sender, Subscriber};
use zirbana_jobs::{InitialPosition, NewJob, Outcome, WorkerConfig};
use zirbana_leases::LeaseError;
use zirbana_postgres::installation::POOLER;
use zirbana_postgres_tests::sqlstate;
use zirbana_resources::{Cache, KeyValue, ObjectStorage, Queue, QueueReceiver, QueueSender, RelationalDatabase, Request, Resource, Stream};

use crate::support::checkout::Checkout;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::fixtures::{Holder, Inventory, database, engine_at, home_of_run, tenants, until};
use crate::support::programs::site;
use crate::support::stores::call;
use crate::support::{ENGINE, home, own_home, session_on, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const DB: Resource<RelationalDatabase, Request> = shop("ZIRBANA_DB", "db", r#"{"postgres":{}}"#);

const NOTES: Resource<RelationalDatabase, Request> = shop("ZIRBANA_NOTES", "notes", r#"{"postgres":{"extensions":["vector"],"structure":"sql","settings":{"statement_timeout":"1137ms"}}}"#);

const STOCK: Resource<RelationalDatabase, Request> = shop("ZIRBANA_STOCK", "stock", r#"{"postgres":{"structure":"sql"}}"#);

const RECEIPTS: Resource<Queue, Request> = shop("ZIRBANA_RECEIPTS", "receipts", r#"{"queue":{"database":"db"}}"#);

const SENT: Resource<QueueSender, Request> = shop("ZIRBANA_SENT", "sent", r#"{"queue":{"name":"receipts","database":"db"}}"#);

const RECEIVED: Resource<QueueReceiver, Request> = shop("ZIRBANA_RECEIVED", "received", r#"{"receive":{"queue":{"name":"receipts"},"database":"db"}}"#);

const EVENTS: Resource<Stream, Request> = shop("ZIRBANA_EVENTS", "events", r#"{"stream":{}}"#);

const PAGES: Resource<Cache, Request> = shop("ZIRBANA_PAGES", "pages", r#"{"cache":{}}"#);

const CARTS: Resource<KeyValue, Request> = shop("ZIRBANA_CARTS", "carts", r#"{"kv":{}}"#);

const PHOTOS: Resource<ObjectStorage, Request> = shop("ZIRBANA_PHOTOS", "photos", r#"{"bucket":{}}"#);

const CONTRACTS: Resource<ObjectStorage, Request> = shop("ZIRBANA_CONTRACTS", "contracts", r#"{"bucket":{"lock":true}}"#);

// --- [FIXTURES] ------------------------------------------------------------------------

const fn shop<T>(variable: &'static str, key: &'static str, declaration: &'static str) -> Resource<T, Request> {
    Resource::new("shop", variable).with_request(Request { key, declaration, local: None })
}

fn engine(directory: &Path) -> Result<Engine, Box<dyn Error>> { Ok(engine_at(&home_of_run()?, directory)?) }

fn declaring(tables: impl IntoIterator<Item = (String, String)>) -> Result<TempDir, Box<dyn Error>> {
    let project = tempfile::tempdir()?;
    fs_err::create_dir(project.path().join("sql"))?;
    tables.into_iter().try_for_each(|(name, statement)| fs_err::write(project.path().join(format!("sql/{name}.sql")), statement))?;
    Ok(project)
}

fn absent() -> Value { json!({ "resources": [{ "key": "db", "request": { "postgres": { "structure": "absent" } } }] }) }

async fn server_and_pooler(docker: &Docker, identity: &str) -> Result<[String; 2], Box<dyn Error>> {
    let suffix = format!("-{POOLER}");
    let (poolers, servers) = Inventory::of_home(docker, identity).await?.containers.into_iter().partition::<Vec<_>, _>(|name| name.ends_with(&suffix));
    match (<[String; 1]>::try_from(servers), <[String; 1]>::try_from(poolers)) {
        (Ok([server]), Ok([pooler])) => Ok([server, pooler]),
        others => Err(format!("one server and its pooler were expected: {others:?}").into()),
    }
}

async fn keys(url: &str) -> redis::RedisResult<MultiplexedConnection> { redis::Client::open(url)?.get_multiplexed_async_connection().await }

#[derive(Debug, Clone, Copy)]
enum Ending {
    Stop,
    Crash,
}

impl Ending {
    async fn end<T>(self, container: &Container<T>) -> Result<(), FixtureError> {
        match self {
            Self::Stop => container.stop().await,
            Self::Crash => container.crash().await,
        }
    }
}

struct Files<'fixture> {
    client: Client,
    bucket: &'fixture str,
}

impl<'fixture> Files<'fixture> {
    fn open(leased: &'fixture ObjectStorage) -> Result<Self, Box<dyn Error>> {
        let configuration = Builder::new()
            .behavior_version_latest()
            .http_client(zirbana_accounts::aws_sdk::http_client())
            .endpoint_url(&leased.endpoint)
            .region(Region::new(leased.region.clone()))
            .credentials_provider(Credentials::new(&leased.access_key_id, &*leased.secret_access_key, None, None, "fixture"))
            .force_path_style(leased.force_path_style)
            .request_checksum_calculation(leased.request_checksum_calculation.parse()?)
            .retry_config(RetryConfig::disabled());
        Ok(Self { client: Client::from_conf(configuration.build()), bucket: &leased.bucket })
    }

    async fn write(&self, contents: &'static str) -> Result<(), String> {
        let written = self.client.put_object().bucket(self.bucket).key("page").body(ByteStream::from_static(contents.as_bytes())).send().await;
        written.map(drop).map_err(|refused| refused.code().unwrap_or_default().to_owned())
    }

    async fn read(&self, bucket: &str) -> Result<String, String> {
        let held = self.client.get_object().bucket(bucket).key("page").send().await.map_err(|refused| refused.code().unwrap_or_default().to_owned())?;
        Ok(String::from_utf8_lossy(&held.body.collect().await.map_err(|error| error.to_string())?.into_bytes()).into_owned())
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTENTS]

#[tokio::test]
async fn databases_and_streams_of_two_fixtures_on_one_server_have_the_rights_of_their_app_and_none_on_each_other() -> Result<(), Box<dyn Error>> {
    const FIRST: &str = "INSERT INTO note (body, place) VALUES ('mine', '[1,2,3]') RETURNING id, place <-> '[1,2,7]', current_setting('statement_timeout')";
    const COUNT: &str = "SELECT count(*) FROM note";
    let project = declaring([("note".to_owned(), "CREATE TABLE note (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, body text NOT NULL, place vector(3));".to_owned())])?;
    let engine = engine(project.path())?;
    let lease = || engine.fixture((NOTES, EVENTS)).into_future();
    let (mine, theirs) = tokio::join!(lease(), lease());
    let (mine, theirs) = (mine?, theirs?);
    let ((notes, events), (their_notes, their_events)) = (&*mine, &*theirs);
    let [published, their_published] = [events.url.parse::<PgConnectOptions>()?, their_events.url.parse()?];
    assert_eq!((notes.port, published.get_port()), (their_notes.port, their_published.get_port()), "servers of two fixtures at once");

    let (mut pooled, mut direct) = (PgConnection::connect(&notes.pool_url).await?, PgConnection::connect(&notes.url).await?);
    let (mut reader, mut other) = (PgConnection::connect(&notes.read_url).await?, PgConnection::connect(&their_notes.url).await?);
    assert_eq!(sqlx::query_as::<_, (i64, f64, String)>(FIRST).fetch_one(&mut pooled).await?, (1, 4.0, "1137ms".to_owned()), "identity, extension and setting");
    let altered = sqlstate(sqlx::query("ALTER TABLE note ADD COLUMN extra text").execute(&mut direct).await)?;
    let deleted = sqlstate(sqlx::query("DELETE FROM note").execute(&mut reader).await)?;
    assert_eq!([altered.as_deref(), deleted.as_deref()], [Some("42501"), Some("25006")], "the app changes its schema, and its reader a row");
    let rows = [sqlx::query_scalar::<_, i64>(COUNT).fetch_one(&mut reader).await?, sqlx::query_scalar(COUNT).fetch_one(&mut other).await?];
    assert_eq!(rows, [1, 0], "rows of each");

    events.send(&mut PgConnection::connect_with(&published).await?, &NewJob::new(&"opened")?).await?;
    let subscriber = events.subscribe("reader", InitialPosition::Start, WorkerConfig::default()).await?;
    let event = subscriber.poll(1).await?.ok_or("the subscriber stopped")?;
    assert_eq!(event.envelope().decode::<&str>()?, "opened");
    event.complete(Outcome::Completed).await?;
    subscriber.close().await?;

    let login = their_notes.url.parse::<PgConnectOptions>()?;
    let intruding = [login.database(&notes.database), their_published.database(published.get_database().unwrap_or_default())];
    for login in intruding {
        assert_eq!(sqlstate(PgConnection::connect_with(&login).await)?.as_deref(), Some("42501"), "another fixture opens {:?}", login.get_database());
    }
    Ok(())
}

#[tokio::test]
async fn keys_of_two_fixtures_on_one_server_answer_to_their_own_logins_alone() -> Result<(), Box<dyn Error>> {
    let engine = engine(Path::new("."))?;
    let lease = || engine.fixture((CARTS, PAGES)).into_future();
    let (mine, theirs) = tokio::join!(lease(), lease());
    let (mine, theirs) = (mine?, theirs?);
    let ((carts, pages), (their_carts, their_pages)) = (&*mine, &*theirs);
    assert_eq!([carts.port, pages.port], [their_carts.port, their_pages.port], "servers of two fixtures at once");
    let kept = [[(&carts.url, &carts.prefix), (&their_carts.url, &their_carts.prefix)], [(&pages.url, &pages.prefix), (&their_pages.url, &their_pages.prefix)]];
    for [(url, prefix), (other_url, other_prefix)] in kept {
        let (own, other) = (keys(url).await?, keys(other_url).await?);
        let [key, other_key] = [prefix, other_prefix].map(|prefix| format!("{prefix}a"));
        call::<()>(&own, &["SET", &key, "mine"]).await?;
        assert_eq!(call::<String>(&own, &["GET", &key]).await?, "mine", "value at {key}");
        assert_eq!(call::<Option<String>>(&other, &["GET", &other_key]).await?, None, "value at {other_key}");
        assert_eq!(call::<Option<String>>(&other, &["GET", &key]).await.map_err(|refused| refused.code().map(str::to_owned)), Err(Some("NOPERM".to_owned())), "{other_prefix} reads {key}");
    }
    Ok(())
}

#[tokio::test]
async fn buckets_of_two_fixtures_on_one_store_answer_to_their_own_keys_alone_beside_one_that_keeps_its_first_contents() -> Result<(), Box<dyn Error>> {
    let engine = engine(Path::new("."))?;
    let (mine, theirs) = tokio::join!(engine.fixture((PHOTOS, CONTRACTS)).into_future(), engine.fixture(PHOTOS).into_future());
    let (mine, theirs) = (mine?, theirs?);
    let (photos, contracts) = &*mine;
    assert_eq!(photos.endpoint, theirs.endpoint, "stores of two fixtures at once");
    let (own, locked, other) = (Files::open(photos)?, Files::open(contracts)?, Files::open(&theirs)?);
    own.write("first").await?;
    locked.write("first").await?;
    assert_eq!([own.write("second").await, locked.write("second").await], [Ok(()), Err("PreconditionFailed".to_owned())], "second write to an open and to a locked bucket");
    assert_eq!([own.read(own.bucket).await?, locked.read(locked.bucket).await?], ["second", "first"], "contents of both after it");
    assert_eq!(
        [other.read(other.bucket).await, other.read(own.bucket).await],
        [Err("NoSuchKey".to_owned()), Err("AccessDenied".to_owned())],
        "what another fixture reads in its own bucket and in this one"
    );
    Ok(())
}

#[rstest]
#[case::with_both_sides(RECEIPTS)]
#[case::that_sends(SENT.queue())]
#[case::that_receives(RECEIVED.queue())]
#[tokio::test]
async fn a_message_commits_with_the_rows_of_its_database_and_reaches_the_test_of_an_app(#[case] queue: Resource<Queue, Request>) -> Result<(), Box<dyn Error>> {
    let shop = engine(Path::new("."))?.fixture((DB, queue)).await?;
    let (db, receipts) = &*shop;
    let mut app = PgConnection::connect(&db.url).await?;
    sqlx::raw_sql("CREATE TABLE orders (id integer PRIMARY KEY)").execute(&mut app).await?;
    let mut declined = app.begin().await?;
    sqlx::raw_sql("INSERT INTO orders VALUES (17)").execute(&mut *declined).await?;
    receipts.send(&mut *declined, &NewJob::new(&17)?).await?;
    declined.rollback().await?;
    let mut placed = app.begin().await?;
    sqlx::raw_sql("INSERT INTO orders VALUES (29)").execute(&mut *placed).await?;
    receipts.send(&mut *placed, &NewJob::new(&29)?).await?;
    placed.commit().await?;

    let worker = receipts.worker(WorkerConfig::default()).await?;
    let delivery = worker.poll(1).await?.ok_or("the worker stopped")?;
    let received = delivery.envelope().decode::<i32>()?;
    delivery.complete(Outcome::Completed).await?;
    worker.close().await?;
    let orders = sqlx::query_scalar::<_, i32>("SELECT id FROM orders").fetch_all(&mut app).await?;
    assert_eq!((received, orders), (29, vec![29]), "first message and all orders");
    Ok(())
}

#[tokio::test]
async fn twenty_four_fixtures_at_once_each_get_a_copy_of_a_schema_with_three_hundred_tables() -> Result<(), Box<dyn Error>> {
    let project = declaring((0..300).map(|index| (format!("{index:03}"), format!("CREATE TABLE stock_{index} (id bigint PRIMARY KEY, name text NOT NULL);"))))?;
    let engine = engine(project.path())?;
    let counting = (0..24).map(async |_| {
        let stock = engine.fixture(STOCK).await?;
        let mut app = PgConnection::connect(&stock.url).await?;
        let tables = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_tables WHERE schemaname = 'public'").fetch_one(&mut app).await?;
        Ok::<_, Box<dyn Error>>((stock.database.clone(), tables))
    });
    let counted = join_all(counting).await.into_iter().collect::<Result<BTreeSet<_>, _>>()?;
    assert_eq!(counted.into_iter().map(|(_, tables)| tables).counts(), HashMap::from([(300, 24)]), "tables in each database of its own");
    Ok(())
}

#[tokio::test]
async fn a_lease_reads_the_schema_of_the_nearest_project() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new("nearest").await?;
    let registered = trial.beside()?;
    trial.declare(&trial.backend().apps(site("api", "open")))?;
    registered.define(&json!({ "apps": [{ "id": "app:api", "source": { "node": { "path": "./apps/api" } } }] }))?;
    registered.write("apps/api/package.json", "{}")?;
    succeeded(registered.engine(&["generate"]).output().await?)?;
    fs_err::remove_file(registered.root.path().join("backend.ts"))?;
    let [home, root, former] = [trial.home.path(), trial.root.path(), registered.root.path()].map(fs_err::canonicalize);
    let (home, root, former) = (home?, root?, former?);
    let (nested, bare) = (root.join("worktree"), home.join("bare"));
    let [through_link, in_nested, in_former] = [home.join("link/apps/api"), nested.join("apps/api"), former.join("worktree/apps/api")];
    [&root.join("apps/api"), &in_nested, &in_former, &bare].into_iter().try_for_each(fs_err::create_dir_all)?;
    fs_err::copy(root.join("backend.ts"), nested.join("backend.ts"))?;
    fs_err::os::unix::fs::symlink(&root, home.join("link"))?;

    let _session = trial.session_process().await?;
    let endpoint = docker_host()?;
    let reading = [(&through_link, &root), (&in_nested, &nested), (&in_former, &former), (&bare, &bare)].map(async |(directory, project)| {
        let mut holder = Holder::start(&home, directory, &endpoint)?;
        let answer = holder.acquire(&absent()).await;
        holder.leave().await?;
        let folder = format!("`{}`", project.join("absent").display());
        let is_named = matches!(&answer, Err(LeaseError::Refused(refused)) if refused.message().contains(&folder));
        Ok::<_, Box<dyn Error>>((!is_named).then(|| format!("{answer:?} in {} does not name {folder}", directory.display())))
    });
    let unnamed = join_all(reading).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(unnamed, [""; 0], "leases that read the schema of another folder");
    Ok(())
}

// --- [SERVERS]

#[tokio::test]
async fn a_server_of_its_own_comes_back_at_its_address_with_what_was_committed() -> Result<(), Box<dyn Error>> {
    let shop = engine(Path::new("."))?.fixture((DB, CARTS, CONTRACTS)).own().await?;
    let (db, carts, contracts) = &*shop;
    let (files, cart) = (Files::open(contracts)?, format!("{}17", carts.prefix));
    files.write("committed").await?;
    sqlx::raw_sql("CREATE TABLE sale (number integer)").execute(&mut PgConnection::connect(&db.url).await?).await?;
    for (number, ending) in [(1, Ending::Stop), (2, Ending::Crash)] {
        let (mut writer, session) = (PgConnection::connect(&db.url).await?, keys(&carts.url).await?);
        sqlx::query("INSERT INTO sale VALUES ($1)").bind(number).execute(&mut writer).await?;
        sqlx::raw_sql("BEGIN; INSERT INTO sale VALUES (17)").execute(&mut writer).await?;
        call::<()>(&session, ("SET", &cart, number)).await?;
        let ended: [_; 3] = tokio::join!(ending.end(db), ending.end(carts), ending.end(contracts)).into();
        ended.into_iter().collect::<Result<(), _>>()?;
        let answers = [writer.ping().await.is_ok(), call::<i32>(&session, ("GET", &cart)).await.is_ok(), files.read(files.bucket).await.is_ok()];
        assert_eq!(answers, [false; 3], "whether the sessions and the object store answer after {ending:?}");
        let started: [_; 3] = tokio::join!(db.start(), carts.start(), contracts.start()).into();
        started.into_iter().collect::<Result<(), _>>()?;
        assert_eq!(files.read(files.bucket).await?, "committed", "the contract at the first request after {ending:?}");
        assert_eq!(call::<i32>(&keys(&carts.url).await?, ("GET", &cart)).await?, number, "the cart after {ending:?}");
    }
    for url in [&db.url, &db.pool_url] {
        let sales = sqlx::query_scalar::<_, i32>("SELECT number FROM sale ORDER BY number").fetch_all(&mut PgConnection::connect(url).await?).await?;
        assert_eq!(sales, [1, 2], "rows through the server and its pooler");
    }
    assert_eq!(files.write("second").await, Err("PreconditionFailed".to_owned()), "a second write to a locked bucket");
    Ok(shop.release().await?)
}

#[tokio::test]
async fn a_shared_server_that_lost_its_pooler_gets_another_and_one_that_died_a_successor() -> Result<(), Box<dyn Error>> {
    let (docker, home) = (local_docker().await?, home()?);
    let identity = own_home(&docker, home.path())?;
    let _session = session_on(home.path(), &docker, false).await?;
    let engine = engine_at(home.path(), home.path())?;
    let former = engine.fixture(DB).await?;
    let [server, pooler] = server_and_pooler(&docker, &identity).await?;

    docker.remove(&pooler).await?;
    let next = engine.fixture(DB).await?;
    for url in [&next.pool_url, &former.pool_url] {
        PgConnection::connect(url).await?.close().await?;
    }
    docker.remove(&server).await?;
    let last = engine.fixture(DB).await?;
    PgConnection::connect(&last.url).await?.close().await?;
    former.release().await?;
    next.release().await?;
    Ok(last.release().await?)
}

// --- [WITHDRAWALS]

#[tokio::test]
async fn a_server_withdrawn_before_it_is_granted_leaves_nothing_however_far_it_got() -> Result<(), Box<dyn Error>> {
    let (docker, home) = (local_docker().await?, home()?);
    let identity = own_home(&docker, home.path())?;
    let (socket, inspection) = (home.path().join("docker.sock"), Pause::before(0));
    let _relay = wire::http(&socket, docker.host().local_socket().ok_or("the engine has no local socket")?, &inspection.point, |_, uri| uri.path().contains("/images/"))?;
    let _session = session_on(home.path(), &Docker::connect(Host::socket(&socket))?, false).await?;
    let start = || Holder::start(home.path(), home.path(), &format!("unix://{}", socket.display()));
    let containers = async || Ok::<_, Box<dyn Error>>(Inventory::of_home(&docker, &identity).await?.containers);
    let mut staying = start()?;
    assert_matches!(staying.acquire(&absent()).await, Err(LeaseError::Refused(_)), "a holder that keeps the session open without a lease");

    let mut leaving = start()?;
    let _inspecting = inspection.during(leaving.acquire(&database("own"))).await?;
    timeout(Duration::from_secs(10), leaving.leave()).await.map_err(|_| "a withdrawn lease waits for its image")??;
    assert_eq!(containers().await?, BTreeSet::new(), "after a lease that waited for its image was withdrawn");
    for count in [1, 2] {
        let (mut leaving, request) = (start()?, database("own"));
        tokio::select! {
            created = until(&containers, |names| names.len() >= count) => drop(created?),
            granted = leaving.acquire(&request) => return Err(format!("{granted:?} before {count} containers were seen").into()),
        }
        leaving.leave().await?;
        assert_eq!(until(&containers, BTreeSet::is_empty).await?, BTreeSet::new(), "after a lease that had {count} containers was withdrawn");
    }
    staying.leave().await?;
    assert_eq!(until(async || Ok(Inventory::of_home(&docker, &identity).await?), |now| *now == Inventory::default()).await?, Inventory::default(), "once nobody uses the session");
    Ok(())
}

#[tokio::test]
async fn a_database_withdrawn_while_its_roles_its_copy_or_its_grants_are_made_leaves_the_server_it_shares() -> Result<(), Box<dyn Error>> {
    const BLOCKED: &str = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE cardinality(pg_blocking_pids(pid)) > 0)";
    const OBSERVER: &str = "CREATE ROLE observer SUPERUSER LOGIN PASSWORD 'observer'";
    const TEMPLATE: &str = r"SELECT datname, (SELECT count(*) FROM pg_database) FROM pg_database WHERE datname LIKE 'template\_%'";
    let (docker, home) = (local_docker().await?, home()?);
    let identity = own_home(&docker, home.path())?;
    let _session = session_on(home.path(), &docker, false).await?;
    let engine = zirbana_deployment::host::engine::Engine::read(ENGINE.into())?;
    let mut process = SessionProcess::connect(home.path(), &engine, &docker).await?.client().await?;
    let mut sessions = async || Ok::<_, Box<dyn Error>>(process.status::<Status>().await?.sessions);
    let kept = engine_at(home.path(), home.path())?.fixture(DB).await?;
    let [server, _] = server_and_pooler(&docker, &identity).await?;
    let signing_up = ["psql", "--username=postgres", "-Xq", "--set=ON_ERROR_STOP=1", "--command", OBSERVER].map(str::to_owned);
    docker.output(&server, ExecConfig { cmd: Some(signing_up.into()), ..ExecConfig::default() }).await?;
    let login = kept.url.parse::<PgConnectOptions>()?.username("observer").password("observer").database("postgres");
    let (mut blocker, mut observer) = (PgConnection::connect_with(&login).await?, PgConnection::connect_with(&login).await?);
    let (template, databases) = sqlx::query_as::<_, (String, i64)>(TEMPLATE).fetch_one(&mut observer).await?;
    let (before, alone) = (tenants(&mut observer).await?, sessions().await?);

    let steps = [
        ("LOCK TABLE pg_catalog.pg_authid IN SHARE MODE".to_owned(), BLOCKED.to_owned()),
        (format!("COMMENT ON DATABASE {template} IS 'held'"), BLOCKED.to_owned()),
        ("SELECT".to_owned(), format!("SELECT count(*) > {databases} FROM pg_database")),
    ];
    for (hold, is_reached) in steps {
        let mut holding = blocker.begin().await?;
        sqlx::raw_sql(AssertSqlSafe(hold.clone())).execute(&mut *holding).await?;
        let (mut leaving, request) = (Holder::start(home.path(), home.path(), &docker_host()?)?, database("shared"));
        let reaching = async || Ok(sqlx::query_scalar::<_, bool>(AssertSqlSafe(is_reached.clone())).fetch_one(&mut observer).await?);
        tokio::select! {
            is_reached = until(reaching, |is_reached| *is_reached) => assert!(is_reached?, "no lease comes as far as `{hold}`"),
            granted = leaving.acquire(&request) => assert_matches!(granted, Ok(_), "beside `{hold}`"),
        }
        leaving.killed().await?;
        holding.rollback().await?;
        assert_eq!(until(&mut sessions, |now| *now == alone).await?, alone, "leases once the test process was killed at `{hold}`");
        assert_eq!(tenants(&mut observer).await?, before, "databases and roles once the test process was killed at `{hold}`");
    }
    Ok(kept.release().await?)
}
