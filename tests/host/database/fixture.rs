use core::error::Error;
use core::time::Duration;
use core::{array, assert_matches};
use std::collections::{BTreeSet, HashMap};

use futures::future::join_all;
use itertools::Itertools;
use redis::RedisResult;
use redis::aio::MultiplexedConnection;
use rstest::rstest;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::time::timeout;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{app, node};
use zirbana_deployment::development::sessions::SessionKey;
use zirbana_docker_tests::Call;
use zirbana_faults::Pause;
use zirbana_fixtures::{Engine, FixtureError};
use zirbana_jobs::Outcome::Completed;
use zirbana_jobs::resources::{Receiver, Sender, Subscriber};
use zirbana_jobs::{InitialPosition, NewJob, WorkerConfig};
use zirbana_leases::LeaseError;
use zirbana_leases::pool::Occupancy;
use zirbana_postgres::installation::POOLER;
use zirbana_postgres_tests::sqlstate;
use zirbana_resources::{Cache, KeyValue, ObjectStorage, Queue, QueueReceiver, QueueSender, RelationalDatabase, Request, Resource, Stream};

use crate::support::Invocation;
use crate::support::checkout::Checkout;
use crate::support::fixtures::{Holder, Kind, eventually, settles, tenants};
use crate::support::programs::site;
use crate::support::stores::{Answer, Bucket, Tenant, call, holding};

// --- [VALUES] --------------------------------------------------------------------------

const DB: Resource<RelationalDatabase, Request> = shop("ZIRBANA_DB", "db", r#"{"postgres":{}}"#);

const RECEIPTS: Resource<Queue, Request> = shop("ZIRBANA_RECEIPTS", "receipts", r#"{"queue":{"database":"db"}}"#);
const SENT: Resource<QueueSender, Request> = shop("ZIRBANA_SENT", "sent", r#"{"queue":{"name":"receipts","database":"db"}}"#);
const RECEIVED: Resource<QueueReceiver, Request> = shop("ZIRBANA_RECEIVED", "received", r#"{"receive":{"queue":{"name":"receipts"},"database":"db"}}"#);

const CARTS: Resource<KeyValue, Request> = shop("ZIRBANA_CARTS", "carts", r#"{"kv":{}}"#);

const PHOTOS: Resource<ObjectStorage, Request> = shop("ZIRBANA_PHOTOS", "photos", r#"{"bucket":{}}"#);
const CONTRACTS: Resource<ObjectStorage, Request> = shop("ZIRBANA_CONTRACTS", "contracts", r#"{"bucket":{"lock":true}}"#);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn containers(trial: &Checkout) -> Outcome<BTreeSet<String>> { Ok(trial.objects().await?.into_iter().filter_map(|(kind, name)| (kind == Kind::Container).then_some(name)).collect()) }

async fn server_and_pooler(trial: &Checkout) -> Outcome<[String; 2]> {
    let suffix = format!("-{POOLER}");
    let (poolers, servers) = containers(trial).await?.into_iter().partition::<Vec<_>, _>(|name| name.ends_with(&suffix));
    match (<[String; 1]>::try_from(servers), <[String; 1]>::try_from(poolers)) {
        (Ok([server]), Ok([pooler])) => Ok([server, pooler]),
        others => Err(format!("one server and its pooler were expected: {others:?}").into()),
    }
}

async fn keys(url: &str) -> RedisResult<MultiplexedConnection> { redis::Client::open(url)?.get_multiplexed_async_connection().await }

// --- [FIXTURES] ------------------------------------------------------------------------

const fn shop<T>(variable: &'static str, key: &'static str, declaration: &'static str) -> Resource<T, Request> {
    Resource::new("shop", variable).with_request(Request { key, declaration, local: None })
}

fn database(instance: &str) -> Value { json!({ "resources": [{ "key": "db", "request": { "postgres": {} } }], "instance": instance }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTENTS]

#[tokio::test]
async fn two_fixtures_on_the_same_servers_have_the_rights_of_their_app_and_none_on_each_other() -> Outcome {
    const NOTES: Resource<RelationalDatabase, Request> = Resource::new("shop", "ZIRBANA_NOTES").with_request(Request {
        key: "notes",
        declaration: r#"{"postgres":{"extensions":["vector"],"structure":"sql","settings":{"statement_timeout":"1137ms"}}}"#,
        local: Some(r#"{"postgres":{"work_mem":"7MB"}}"#),
    });
    const EVENTS: Resource<Stream, Request> = shop("ZIRBANA_EVENTS", "events", r#"{"stream":{}}"#);
    const PAGES: Resource<Cache, Request> = shop("ZIRBANA_PAGES", "pages", r#"{"cache":{}}"#);
    const FIRST: &str = "INSERT INTO note (body, place) VALUES ('mine', '[1,2,3]') RETURNING id, place <-> '[1,2,7]', current_setting('statement_timeout'), current_setting('work_mem')";
    let trial = Checkout::new("isolated").await?;
    trial.write("sql/note.sql", "CREATE TABLE note (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, body text NOT NULL, place vector(3));")?;
    let _session = trial.session_process().await?;
    let engine = trial.fixtures();
    let lease = || engine.fixture((DB, CARTS, PHOTOS, PAGES, CONTRACTS, NOTES, EVENTS));
    let (mine, theirs) = tokio::join!(lease(), lease());
    let leases = [mine?, theirs?];
    let [here, there] = leases.each_ref().map(|lease| ([lease.0.port, lease.1.port, lease.3.port, lease.5.port], [lease.2.endpoint.clone(), lease.4.endpoint.clone()]));
    assert_eq!(here, there, "servers of two fixtures at once");
    let [own, other] = leases.each_ref().try_map(|lease| Tenant::leased(&lease.0, &lease.1, &lease.2))?;
    own.write("mine").await?;
    assert_eq!(other.read().await?, array::repeat(Answer::Nothing), "row, key and object of the other fixture");
    assert_eq!(own.asked_by(&other).read().await?, array::repeat(Answer::Denied), "what its logins get here");
    assert_eq!(own.read().await?, holding(["mine"; 3]));

    let [(_, _, _, pages, contracts, notes, events), (_, _, _, their_pages, .., their_events)] = leases.each_ref().map(|lease| &**lease);
    let (cache, their_cache, key) = (keys(&pages.url).await?, keys(&their_pages.url).await?, format!("{}a", pages.prefix));
    call::<()>(&cache, &["SET", &key, "mine"]).await?;
    assert_eq!(call::<String>(&their_cache, &["GET", &key]).await.map_err(|refused| refused.code().map(str::to_owned)), Err(Some("NOPERM".to_owned())), "a cached value of this fixture");
    let contract = Bucket::leased(contracts)?;
    assert_eq!([contract.put("first").await, contract.put("second").await], [Ok(()), Err("PreconditionFailed".to_owned())], "writes to a locked bucket");
    assert_eq!(contract.read().await?, Answer::Holds("first".to_owned()));

    let (mut pooled, mut direct, mut reader) = (PgConnection::connect(&notes.pool_url).await?, PgConnection::connect(&notes.url).await?, PgConnection::connect(&notes.read_url).await?);
    assert_eq!(
        sqlx::query_as::<_, (i64, f64, String, String)>(FIRST).fetch_one(&mut pooled).await?,
        (1, 4.0, "1137ms".to_owned(), "7MB".to_owned()),
        "identity, extension, and the settings of the database and its server"
    );
    let altered = sqlstate(sqlx::query("ALTER TABLE note ADD COLUMN extra text").execute(&mut direct).await)?;
    let deleted = sqlstate(sqlx::query("DELETE FROM note").execute(&mut reader).await)?;
    assert_eq!([altered.as_deref(), deleted.as_deref()], [Some("42501"), Some("25006")], "the app changes its schema, and its reader a row");
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note").fetch_one(&mut reader).await?, 1, "rows that the reader sees");

    let published = events.url.parse::<PgConnectOptions>()?;
    events.send(&mut PgConnection::connect_with(&published).await?, &NewJob::new(&"opened")?).await?;
    let subscriber = events.subscribe("reader", InitialPosition::Start, WorkerConfig::default()).await?;
    let event = subscriber.poll(1).await?.ok_or("the subscriber stopped")?;
    assert_eq!(event.envelope().decode::<&str>()?, "opened");
    event.complete(Completed).await?;
    subscriber.close().await?;
    let intruding = their_events.url.parse::<PgConnectOptions>()?.database(published.get_database().unwrap_or_default());
    assert_eq!(sqlstate(PgConnection::connect_with(&intruding).await)?.as_deref(), Some("42501"), "the other fixture opens the database of the stream");
    Ok(())
}

#[rstest]
#[case::with_both_sides(RECEIPTS)]
#[case::that_sends(SENT.queue())]
#[case::that_receives(RECEIVED.queue())]
#[tokio::test]
async fn a_message_commits_with_the_rows_of_its_database_and_reaches_the_test_of_an_app(#[case] queue: Resource<Queue, Request>) -> Outcome {
    let trial = Checkout::new("messages").await?;
    let _session = trial.session_process().await?;
    let shop = trial.fixtures().fixture((DB, queue)).await?;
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
    delivery.complete(Completed).await?;
    worker.close().await?;
    let orders = sqlx::query_scalar::<_, i32>("SELECT id FROM orders").fetch_all(&mut app).await?;
    assert_eq!((received, orders), (29, vec![29]), "first message and all orders");
    Ok(())
}

#[tokio::test]
async fn twenty_four_fixtures_at_once_each_get_a_copy_of_a_schema_with_three_hundred_tables() -> Outcome {
    const STOCK: Resource<RelationalDatabase, Request> = shop("ZIRBANA_STOCK", "stock", r#"{"postgres":{"structure":"sql"}}"#);
    let trial = Checkout::new("crowded").await?;
    (0..300).try_for_each(|index| trial.write(&format!("sql/{index:03}.sql"), &format!("CREATE TABLE stock_{index} (id bigint PRIMARY KEY, name text NOT NULL);")))?;
    let _session = trial.session_process().await?;
    let engine = trial.fixtures();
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
async fn a_lease_reads_the_schema_of_the_nearest_project() -> Outcome {
    const ABSENT: Resource<RelationalDatabase, Request> = shop("ZIRBANA_DB", "db", r#"{"postgres":{"structure":"absent"}}"#);
    let trial = Checkout::new("nearest").await?;
    let registered = trial.beside()?;
    trial.declare(&trial.backend().apps(site("api", "open")))?;
    registered.declare(&registered.backend().apps(app("api", node("./apps/api"))))?;
    registered.write("apps/api/package.json", "{}")?;
    registered.engine(&["generate"]).text().await?;
    fs_err::remove_file(registered.root.path().join("backend.ts"))?;
    let [home, root, former] = [trial.home.path(), trial.root.path(), registered.root.path()].map(fs_err::canonicalize);
    let (home, root, former) = (home?, root?, former?);
    let (nested, bare) = (root.join("worktree"), home.join("bare"));
    let [through_link, in_nested, in_former] = [home.join("link/apps/api"), nested.join("apps/api"), former.join("worktree/apps/api")];
    [&root.join("apps/api"), &in_nested, &in_former, &bare].into_iter().try_for_each(fs_err::create_dir_all)?;
    fs_err::copy(root.join("backend.ts"), nested.join("backend.ts"))?;
    fs_err::os::unix::fs::symlink(&root, home.join("link"))?;

    let _session = trial.session_process().await?;
    let reading = [(&through_link, &root), (&in_nested, &nested), (&in_former, &former), (&bare, &bare)].map(async |(directory, project)| {
        let (refused, folder) = (Engine { directory: directory.clone(), ..trial.fixtures() }.fixture(ABSENT).await.err(), format!("`{}`", project.join("absent").display()));
        let is_named = refused.as_ref().is_some_and(|refused| refused.reason.contains(&folder));
        Ok::<_, Box<dyn Error>>((!is_named).then(|| format!("{refused:?} in {} does not name {folder}", directory.display())))
    });
    let unnamed = join_all(reading).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(unnamed, [""; 0], "leases that read the schema of another folder");
    Ok(())
}

// --- [SERVERS]

#[tokio::test]
async fn servers_of_their_own_come_back_at_their_addresses_with_what_was_committed() -> Outcome {
    let trial = Checkout::new("crashed").await?;
    let _session = trial.session_process().await?;
    let shop = trial.fixtures().own_fixture((DB, CARTS, PHOTOS, CONTRACTS)).await?;
    let (db, carts, photos, contracts) = &*shop;
    let (tenant, contract) = (Tenant::leased(db, carts, photos)?, Bucket::leased(contracts)?);
    assert_eq!(contract.put("signed").await, Ok(()));
    let begun = async |mark: &str| -> Outcome<PgConnection> {
        tenant.write(mark).await?;
        let mut writer = tenant.session(None).await?;
        sqlx::raw_sql("BEGIN; DELETE FROM kept").execute(&mut writer).await?;
        Ok(writer)
    };
    let returned = async |mark: &str, ended: [Result<(), FixtureError>; 4]| -> Outcome {
        ended.into_iter().collect::<Result<(), _>>()?;
        let answers = [tenant.session(None).await.is_ok(), tenant.set("while", "down").await.is_ok(), tenant.files.read().await.is_ok(), contract.read().await.is_ok()];
        assert_eq!(answers, [false; 4], "whether the servers answer after what ended them, once {mark}");
        let started: [_; 4] = tokio::join!(db.start(), carts.start(), photos.start(), contracts.start()).into();
        started.into_iter().collect::<Result<(), _>>()?;
        assert_eq!(tenant.read().await?, holding([mark; 3]), "row, key and object, of which nobody committed the deletion of the row");
        assert_eq!((contract.read().await?, contract.put("again").await), (Answer::Holds("signed".to_owned()), Err("PreconditionFailed".to_owned())), "a locked bucket");
        Ok(())
    };
    let _open = begun("stopped").await?;
    returned("stopped", tokio::join!(db.stop(), carts.stop(), photos.stop(), contracts.stop()).into()).await?;
    let _open = begun("crashed").await?;
    returned("crashed", tokio::join!(db.crash(), carts.crash(), photos.crash(), contracts.crash()).into()).await?;
    let pooled = sqlx::query_scalar::<_, String>("SELECT mark FROM kept").fetch_all(&mut PgConnection::connect(&db.pool_url).await?).await?;
    assert_eq!(pooled, ["crashed"], "the row through the pooler");
    Ok(shop.release().await?)
}

#[tokio::test]
async fn a_shared_server_that_lost_its_pooler_gets_another_and_one_that_died_a_successor() -> Outcome {
    let trial = Checkout::new("shared").await?;
    let _session = trial.session_process().await?;
    let engine = trial.fixtures();
    let former = engine.fixture(DB).await?;
    let [server, pooler] = server_and_pooler(&trial).await?;

    trial.docker.remove(&pooler).await?;
    let next = engine.fixture(DB).await?;
    for url in [&next.pool_url, &former.pool_url] {
        PgConnection::connect(url).await?.close().await?;
    }
    trial.docker.remove(&server).await?;
    let last = engine.fixture(DB).await?;
    PgConnection::connect(&last.url).await?.close().await?;
    former.release().await?;
    next.release().await?;
    Ok(last.release().await?)
}

// --- [WITHDRAWAL]

#[tokio::test]
async fn a_server_withdrawn_before_it_is_granted_leaves_nothing_however_far_it_got() -> Outcome {
    let trial = Checkout::new("withdrawn").await?;
    let (proxy, inspection) = (trial.proxy()?, Pause::before(0));
    let _interception = proxy.intercept(&inspection.point, |call| matches!(call, Call::Read { path } if path.starts_with("/images/")))?;
    let _session = trial.session_through(&proxy.socket).await?;
    let start = || Holder::start(trial.engine(&[]).through(&proxy.socket));
    let (mut staying, unread) = (start()?, json!({ "resources": [{ "key": "db", "request": { "postgres": { "structure": "absent" } } }] }));
    assert_matches!(staying.acquire(&unread).await, Err(LeaseError::Refused(_)), "a holder that keeps the session open without a lease");

    let mut leaving = start()?;
    let _inspecting = inspection.during(leaving.acquire(&database("own"))).await?;
    timeout(Duration::from_secs(10), leaving.leave()).await.map_err(|_| "a withdrawn lease waits for its image")??;
    assert_eq!(containers(&trial).await?, BTreeSet::new(), "after a lease that waited for its image was withdrawn");
    for count in [1, 2] {
        let (mut leaving, request) = (start()?, database("own"));
        tokio::select! {
            created = eventually(async || Ok((containers(&trial).await?.len() >= count).ok_or("the lease has fewer containers")?)) => created?,
            granted = leaving.acquire(&request) => return Err(format!("{granted:?} before {count} containers were seen").into()),
        }
        leaving.leave().await?;
        settles(async || containers(&trial).await, BTreeSet::new(), &format!("after a lease that had {count} containers was withdrawn")).await?;
    }
    staying.leave().await?;
    settles(async || trial.objects().await, BTreeSet::new(), "once nobody uses the session").await
}

#[tokio::test]
async fn a_database_withdrawn_while_its_roles_its_copy_or_its_grants_are_made_leaves_the_server_it_shares() -> Outcome {
    const BLOCKED: &str = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE cardinality(pg_blocking_pids(pid)) > 0)";
    const OBSERVER: &str = "CREATE ROLE observer SUPERUSER LOGIN PASSWORD 'observer'";
    const TEMPLATE: &str = r"SELECT datname, (SELECT count(*) FROM pg_database) FROM pg_database WHERE datname LIKE 'template\_%'";
    let trial = Checkout::new("granting").await?;
    let _session = trial.session_process().await?;
    let process = trial.sessions().await?;
    let sessions = async || -> Outcome<_> { Ok(process.status::<Vec<(SessionKey, Occupancy)>>().await?.ok_or("the session process has ended")?) };
    let kept = trial.fixtures().fixture(DB).await?;
    let [server, _] = server_and_pooler(&trial).await?;
    trial.docker.run(&server, &["psql", "--username=postgres", "-Xq", "--set=ON_ERROR_STOP=1", "--command", OBSERVER]).await?;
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
        let (mut leaving, request, subject) = (Holder::start(&mut trial.engine(&[]))?, database("shared"), format!("whether a lease comes as far as `{hold}`"));
        let reaching = async || -> Outcome<_> { Ok(sqlx::query_scalar::<_, bool>(AssertSqlSafe(is_reached.clone())).fetch_one(&mut observer).await?) };
        tokio::select! {
            reached = settles(reaching, true, &subject) => reached?,
            granted = leaving.acquire(&request) => assert_matches!(granted, Ok(_), "beside `{hold}`"),
        }
        leaving.killed().await?;
        holding.rollback().await?;
        settles(&sessions, alone.clone(), &format!("leases once the test process was killed at `{hold}`")).await?;
        assert_eq!(tenants(&mut observer).await?, before, "databases and roles once the test process was killed at `{hold}`");
    }
    Ok(kept.release().await?)
}
