use core::assert_matches;
use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::{env, io};

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{Builder, Credentials, Region, retry::RetryConfig};
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::primitives::ByteStream;
use bollard::query_parameters::{EventsOptions, RemoveContainerOptions};
use futures::TryStreamExt;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::{sleep, timeout};
use zirbana::{app::App, literal, project::Document};
use zirbana_configuration::{Library, Reader, Target};
use zirbana_docker::Docker;
use zirbana_faults::{Fault, Line, wire};
use zirbana_fixtures::{Engine, FixtureError};
use zirbana_jobs::resources::{Receiver, Sender, Subscriber};
use zirbana_jobs::{InitialPosition, NewJob, Outcome, WorkerConfig};
use zirbana_leases::LeaseError;
use zirbana_postgres::installation::POOLER;
use zirbana_postgres_tests::sqlstate;
use zirbana_resources::{Cache, KeyValue, ObjectStorage, Queue, QueueReceiver, QueueSender, RelationalDatabase, Request, Resource, Stream};

use crate::support::endpoint::{docker_host, local_docker};
use crate::support::fixtures::{Holder, emptied, engine_at, standing};
use crate::support::stores::call;
use crate::support::{ENGINE, home, link_sdk, own_home, session, session_on};

// --- [FIXTURES] ------------------------------------------------------------------------

const TYPESCRIPT: [&str; 2] = ["node", concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/host/fixtures/borrow.ts")];
const PYTHON: [&str; 2] = [concat!(env!("CARGO_MANIFEST_DIR"), "/../.venv/bin/python"), concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/host/fixtures/borrow.py")];
const SCHEMA: &str = "CREATE TABLE note (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, body text NOT NULL, place vector(3));";

const fn shop<T>(variable: &'static str, key: &'static str, declaration: &'static str) -> Resource<T> { Resource::new("shop", variable).with_request(Request { key, declaration, local: None }) }

const DB: Resource<RelationalDatabase> = shop("ZIRBANA_DB", "db", r#"{"postgres":{}}"#);
const RECEIPTS: Resource<Queue> = shop("ZIRBANA_RECEIPTS", "receipts", r#"{"queue":{"database":"db"}}"#);
const SENT: Resource<QueueSender> = shop("ZIRBANA_SENT", "sent", r#"{"queue":{"name":"receipts","database":"db"}}"#);
const RECEIVED: Resource<QueueReceiver> = shop("ZIRBANA_RECEIVED", "received", r#"{"receive":{"queue":{"name":"receipts"},"database":"db"}}"#);
const EVENTS: Resource<Stream> = shop("ZIRBANA_EVENTS", "events", r#"{"stream":{}}"#);
const PAGES: Resource<Cache> = shop("ZIRBANA_PAGES", "pages", r#"{"cache":{}}"#);
const CARTS: Resource<KeyValue> = shop("ZIRBANA_CARTS", "carts", r#"{"kv":{}}"#);
const PHOTOS: Resource<ObjectStorage> = shop("ZIRBANA_PHOTOS", "photos", r#"{"bucket":{}}"#);
const CONTRACTS: Resource<ObjectStorage> = shop("ZIRBANA_CONTRACTS", "contracts", r#"{"bucket":{"lock":true}}"#);

fn engine() -> Result<Engine, Box<dyn Error>> {
    let run = env::var("NEXTEST_RUN_ID").map_err(|_| "NEXTEST_RUN_ID is not set. Run this case through `cargo nextest run --profile host`, whose cases share a home")?;
    let home = PathBuf::from(format!("/tmp/zirbana.{run:.8}"));
    fs_err::create_dir_all(&home)?;
    Ok(engine_at(&home, Path::new("."))?)
}

async fn refusal(engine: &Engine, declaration: &'static str) -> Result<(i32, String, Option<String>), Box<dyn Error>> {
    match engine.fixture(shop::<RelationalDatabase>("ZIRBANA_DB", "db", declaration)).await {
        Err(FixtureError::Refused { code, message, data }) => Ok((code, message, data)),
        other => Err(format!("{other:?} for {declaration}").into()),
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

#[derive(Debug, Clone, Copy)]
enum Ending {
    Stop,
    Crash,
}

#[derive(Debug, Deserialize)]
struct Borrowed {
    name: String,
    user: String,
    port: u16,
    url: String,
    pool_url: String,
    read_url: String,
}

impl Borrowed {
    async fn write(&self) -> Result<(), Box<dyn Error>> {
        const FIRST: &str = "INSERT INTO note (body, place) VALUES (current_database(), '[1,2,3]') RETURNING id, place <-> '[1,2,7]', current_user::text, current_setting('statement_timeout')";
        let (mut pooled, mut direct) = (PgConnection::connect(&self.pool_url).await?, PgConnection::connect(&self.url).await?);
        let written = sqlx::query_as::<_, (i64, f64, String, String)>(FIRST).fetch_one(&mut pooled).await?;
        assert_eq!(written, (1, 4.0, self.user.clone(), "1137ms".to_owned()), "identity, extension, role and setting of {}", self.name);
        let altered = sqlstate(sqlx::query("ALTER TABLE note ADD COLUMN extra text").execute(&mut direct).await)?;
        assert_eq!(altered.as_deref(), Some("42501"), "the app's role changes the schema of {}", self.name);
        Ok(())
    }

    async fn holds_its_own_row_alone(&self) -> Result<(), Box<dyn Error>> {
        let mut reader = PgConnection::connect(&self.read_url).await?;
        let rows = sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_all(&mut reader).await?;
        let deleted = sqlstate(sqlx::query("DELETE FROM note").execute(&mut reader).await)?;
        assert_eq!((rows.as_slice(), deleted.as_deref()), ([self.name.clone()].as_slice(), Some("25006")), "rows of {} and a write by its reader", self.name);
        Ok(())
    }

    async fn objects(&self, observer: &mut PgConnection) -> Result<(i64, i64), sqlx::Error> {
        sqlx::query_as("SELECT (SELECT count(*) FROM pg_database WHERE starts_with(datname, $1)), (SELECT count(*) FROM pg_roles WHERE starts_with(rolname, $1))")
            .bind(&self.name)
            .fetch_one(observer)
            .await
    }
}

struct Borrower {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl Borrower {
    fn start((project, home): (&Path, &Path), [program, file]: [&str; 2], instance: &str, group: i32) -> io::Result<Self> {
        let modules = format!("{}:{}", concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/python/zirbana/python"), project.display());
        let mut command = Command::new(program);
        command.args([file, ENGINE, instance]).current_dir(project).env("HOME", home).env("DOCKER_HOST", docker_host()?).env("PYTHONPATH", modules);
        let mut child = command.process_group(group).stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
        let (input, output) = child.stdin.take().zip(child.stdout.take()).ok_or_else(|| io::Error::other("the borrower opened no streams"))?;
        Ok(Self { child, input, output: BufReader::new(output).lines() })
    }

    async fn answer<T: DeserializeOwned>(&mut self) -> Result<T, Box<dyn Error>> {
        let line = self.output.next_line().await?.ok_or("a borrower ended before it answered")?;
        Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&line))?)
    }

    async fn leave(&mut self) -> io::Result<()> { self.input.write_all(b"\n").await }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[rstest]
#[case::through_a_link(&["repo"], false, "link/apps/api/bin", "repo")]
#[case::nested_definition(&["repo", "repo/worktree"], false, "repo/worktree/apps/api", "repo/worktree")]
#[case::registered_checkout(&["repo"], true, "repo/worktree/apps/api", "repo")]
#[case::no_project(&[], false, "repo/apps/api", "repo/apps/api")]
#[tokio::test]
async fn fixture_errors_name_the_request_and_the_nearest_schema(#[case] roots: &[&str], #[case] removed: bool, #[case] working: &str, #[case] read_from: &str) -> Result<(), Box<dyn Error>> {
    let (home, project) = (home()?, tempfile::tempdir()?);
    let tree = fs_err::canonicalize(project.path())?;
    fs_err::create_dir_all(tree.join("repo/apps/api/bin"))?;
    fs_err::create_dir_all(tree.join("repo/worktree/apps/api"))?;
    fs_err::os::unix::fs::symlink(tree.join("repo"), tree.join("link"))?;
    link_sdk(&tree)?;
    for root in roots {
        let definition = tree.join(root).join("backend.ts");
        let document = json!({"schema": env!("CARGO_PKG_VERSION"), "backend": "tools", "apps":[{"id":"app:api","source":{"node":{"path":"./apps/api"}}}]});
        fs_err::write(&definition, format!("export default {document};"))?;
        if removed {
            fs_err::write(tree.join(root).join("apps/api/package.json"), "{}")?;
            crate::support::succeeded(Command::new(ENGINE).env("HOME", home.path()).env("DOCKER_HOST", docker_host()?).current_dir(tree.join(root)).arg("generate").output().await?)?;
            fs_err::remove_file(definition)?;
        }
    }
    let _leases = session_on(home.path(), &local_docker().await?, false).await?;
    let engine = engine_at(home.path(), &tree.join(working))?;
    let (code, message, _) = refusal(&engine, r#"{"postgres":{"structure":"absent"}}"#).await?;
    let path = format!("`{}`", tree.join(read_from).join("absent").display());
    assert!(code == -32603 && message.contains(&path), "{path}: {code} {message}");
    let (code, _, field) = refusal(&engine, r#"{"postgres":{"bogus":true}}"#).await?;
    assert_eq!((code, field.as_deref()), (-32602, Some("resources[0].request.postgres")));
    Ok(())
}

#[tokio::test]
async fn a_lease_without_docker_is_refused_with_the_cause_and_the_next_one_asks_again() -> Result<(), Box<dyn Error>> {
    let home = home()?;
    let mut holder = Holder::start(home.path(), "unix:///absent.sock")?;
    for attempt in ["first", "second"] {
        assert_matches!(holder.acquire("shared").await, Err(LeaseError::Refused(refused)) if refused.message.contains("/absent.sock"), "{attempt} lease");
    }
    holder.leave().await
}

#[tokio::test]
async fn a_withdrawn_fixture_waits_for_no_image() -> Result<(), Box<dyn Error>> {
    let (docker, home) = (local_docker().await?, home()?);
    let socket = home.path().join("relay.sock");
    let line = Arc::new(Line::new(Fault::Held, 0));
    let _proxy = wire::http(&socket, docker.host().local_socket().ok_or("missing Docker socket")?, &line, |_, uri| uri.path().contains("/images/"))?;
    let relay = Docker::connect(zirbana_docker::Host::socket(&socket))?;
    let mut leases = session_on(home.path(), &relay, false).await?;
    let mut leaving = Holder::start(home.path(), &format!("unix://{}", socket.display()))?;
    assert_matches!(line.until_killed(leaving.acquire("own")).await, None);
    timeout(Duration::from_secs(10), leaving.leave()).await??;
    Ok(timeout(Duration::from_secs(90), leases.wait()).await.map_err(|_elapsed| "the lease process waits for an image nobody needs")??.exit_ok()?)
}

// --- [HOLDERS]

#[tokio::test]
async fn borrowers_share_a_server_and_no_row_and_the_last_one_killed_leaves_nothing() -> Result<(), Box<dyn Error>> {
    let (docker, home, project) = (local_docker().await?, home()?, tempfile::tempdir()?);
    let scope = own_home(&docker, home.path())?;
    let mut leases = session(home.path()).await?;
    let postgres = json!({"extensions": ["vector"], "structure": "./sql", "settings": {"statement_timeout": "1137ms"}});
    let app = serde_path_to_error::deserialize::<_, App>(json!({"id": "app:shop", "source": {"node": {"path": "./shop"}}, "resources": {"db": {"postgres": postgres}}}))?;
    let readers = [("resources.ts", Target::TypeScript), ("resources.py", Target::Python)].map(|(path, target)| Reader { path: path.into(), target, library: Library::Referenced, .. });
    let files = readers.iter().flat_map(|reader| reader.render(&Document::new(literal!(Name, "shop")), &app));
    files.into_iter().try_for_each(|(path, text)| fs_err::write(project.path().join(path), text))?;
    link_sdk(project.path())?;
    fs_err::create_dir_all(project.path().join("shop/sql"))?;
    fs_err::write(project.path().join("shop/sql/note.sql"), SCHEMA)?;
    let start = |program, instance, group| Borrower::start((project.path(), home.path()), program, instance, group);

    let mut first = start(TYPESCRIPT, "shared", 0)?;
    let group = first.child.id().and_then(|id| i32::try_from(id).ok()).and_then(Pid::from_raw).ok_or("the first borrower ended at once")?;
    let mut second = start(PYTHON, "own", group.as_raw_pid())?;
    let (one, two) = tokio::join!(first.answer::<[Borrowed; 2]>(), second.answer::<[Borrowed; 2]>());
    let ([scoped, kept], [own, other]) = (one?, two?);
    let shared = [&scoped, &kept, &other];
    assert_eq!((shared.map(|database| database.port), standing(&docker, &scope).await?.len()), ([kept.port; 3], 5), "ports, then two servers, two poolers and their network");
    for database in [&scoped, &kept, &own, &other] {
        database.write().await?;
    }
    for database in [&scoped, &kept, &own, &other] {
        database.holds_its_own_row_alone().await?;
    }
    for (mine, theirs) in shared.into_iter().circular_tuple_windows() {
        let intruding = sqlstate(PgConnection::connect_with(&mine.url.parse::<PgConnectOptions>()?.database(&theirs.name)).await)?;
        assert_eq!(intruding.as_deref(), Some("42501"), "{} opens {}", mine.user, theirs.name);
    }

    let (mut observer, mut open) = (PgConnection::connect(&kept.url).await?, PgConnection::connect(&scoped.url).await?);
    sqlx::raw_sql("BEGIN; UPDATE note SET body = 'open'").execute(&mut open).await?;
    assert_eq!(scoped.objects(&mut observer).await?, (1, 3), "database and roles of {} while it is borrowed", scoped.name);
    for borrower in [&mut first, &mut second] {
        borrower.leave().await?;
        assert_eq!(borrower.answer::<String>().await?, "left");
    }
    assert_eq!(scoped.objects(&mut observer).await?, (0, 0), "database and roles of {} after an error left its scope", scoped.name);
    second.leave().await?;
    second.child.wait().await?.exit_ok()?;
    let remaining = standing(&docker, &scope).await?;
    assert_eq!(remaining.len(), 3, "{remaining:?} where one server is shared");

    let pooler = remaining.iter().find(|name| name.ends_with(&format!("-{POOLER}"))).ok_or("the shared server has no pooler")?;
    docker.api().remove_container(pooler.trim_start_matches('/'), Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await?;
    let mut third = start(PYTHON, "shared", group.as_raw_pid())?;
    let [late, last] = third.answer::<[Borrowed; 2]>().await?;
    assert_eq!([late.port, last.port], [kept.port; 2], "a later borrower joins the server that lost its pooler");
    for database in [&late, &last] {
        database.write().await?;
    }
    for database in [&late, &last, &kept] {
        database.holds_its_own_row_alone().await?;
    }

    kill_process_group(group, Signal::KILL).map_err(io::Error::from)?;
    let ended = [first.child.wait().await?, third.child.wait().await?].map(|status| status.signal());
    assert_eq!(ended, [Some(Signal::KILL.as_raw()); 2], "signals that ended the last borrowers");
    timeout(Duration::from_secs(90), leases.wait()).await.map_err(|_elapsed| "the lease process outlives its last borrower")??.exit_ok()?;
    assert_eq!(standing(&docker, &scope).await?, Vec::<String>::new(), "containers and networks after the last borrower");
    Ok(())
}

#[rstest]
#[case::while_its_server_is_new(2)]
#[case::while_its_server_starts(3)]
#[tokio::test]
async fn a_server_withdrawn_before_it_is_granted_is_gone_when_its_engine_ends_though_the_session_lives_on(#[case] objects: usize) -> Result<(), Box<dyn Error>> {
    let (docker, home) = (local_docker().await?, home()?);
    let scope = own_home(&docker, home.path())?;
    let _leases = session(home.path()).await?;
    let (mut staying, mut leaving) = (Holder::start(home.path(), &docker_host()?)?, Holder::start(home.path(), &docker_host()?)?);
    staying.join().await?;
    let filters = HashMap::from([("type".to_owned(), ["container", "network", "volume"].map(str::to_owned).into()), ("event".to_owned(), vec!["create".to_owned()])]);
    let events = docker.api().events(Some(EventsOptions { since: Some(Timestamp::now().as_second().to_string()), until: None, filters: Some(filters) }));
    let beginning = async {
        let mut events = pin!(events);
        while standing(&docker, &scope).await?.len() < objects {
            events.try_next().await?.ok_or("Docker ended its events before the fixture started")?;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    tokio::select! {
        begun = beginning => begun?,
        granted = leaving.acquire("own") => return Err(format!("{granted:?} before {objects} objects stood").into()),
    }
    leaving.leave().await?;
    let emptied = async {
        while standing(&docker, &scope).await?.len() > 1 {
            sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(Duration::from_secs(60), emptied).await.map_err(|_| "more than the network stays beside a session that lives on")??;
    staying.leave().await
}

#[tokio::test]
async fn databases_withdrawn_at_any_moment_of_their_copy_leave_a_shared_server() -> Result<(), Box<dyn Error>> {
    let (docker, home) = (local_docker().await?, home()?);
    own_home(&docker, home.path())?;
    let _leases = session(home.path()).await?;
    let (mut staying, mut leaving) = (Holder::start(home.path(), &docker_host()?)?, Holder::start(home.path(), &docker_host()?)?);
    let kept = staying.acquire("shared").await?;
    let mut observer = PgConnection::connect(kept.values.pointer("/resources/db/URL").and_then(Value::as_str).ok_or("a fixture has a URL")?).await?;
    let held = "SELECT (SELECT array_agg(datname::text ORDER BY datname) FROM pg_database), (SELECT array_agg(rolname::text ORDER BY rolname) FROM pg_roles)";
    let before = sqlx::query_as::<_, (Vec<String>, Vec<String>)>(held).fetch_one(&mut observer).await?;
    let mut withdrawn = 0;
    let granted = loop {
        match timeout(Duration::from_millis(10 * withdrawn), leaving.acquire("shared")).await {
            Ok(granted) => break granted?,
            Err(_) => withdrawn += 1,
        }
    };
    leaving.client.release(granted.handle).await?;
    leaving.leave().await?;
    let restored = async {
        while sqlx::query_as::<_, (Vec<String>, Vec<String>)>(held).fetch_one(&mut observer).await? != before {
            sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, sqlx::Error>(())
    };
    timeout(Duration::from_secs(60), restored).await.map_err(|_| format!("databases or roles stay after {withdrawn} withdrawals"))??;
    observer.close().await?;
    staying.leave().await
}

#[tokio::test]
async fn homes_on_one_docker_have_shared_servers_of_their_own() -> Result<(), Box<dyn Error>> {
    let (docker, home, other) = (local_docker().await?, home()?, home()?);
    own_home(&docker, home.path())?;
    let scope = own_home(&docker, other.path())?;
    let _leases = (session(home.path()).await?, session(other.path()).await?);
    let (mut staying, mut leaving) = (Holder::start(home.path(), &docker_host()?)?, Holder::start(other.path(), &docker_host()?)?);
    let (kept, left) = tokio::join!(staying.acquire("shared"), leaving.acquire("shared"));
    let (kept, _left) = (kept?, left?);
    leaving.leave().await?;
    emptied(&docker, &scope).await?;
    let url = kept.values.pointer("/variables/ZIRBANA_DB_URL").and_then(Value::as_str).ok_or("an app has the variable of its URL")?;
    PgConnection::connect(url).await?.close().await?;
    staying.leave().await
}

#[tokio::test]
async fn a_shared_server_that_died_is_replaced_and_its_former_tenant_can_still_leave() -> Result<(), Box<dyn Error>> {
    let (docker, home) = (local_docker().await?, home()?);
    let scope = own_home(&docker, home.path())?;
    let _leases = session(home.path()).await?;
    let (mut former, mut next) = (Holder::start(home.path(), &docker_host()?)?, Holder::start(home.path(), &docker_host()?)?);
    let lost = former.acquire("shared").await?;
    let containers = standing(&docker, &scope).await?;
    let server = containers.iter().filter_map(|name| name.strip_prefix('/')).find(|name| !name.ends_with(&format!("-{POOLER}"))).ok_or("no server runs")?;
    docker.remove(server).await?;
    let replaced = next.acquire("shared").await?;
    former.client.release(lost.handle).await?;
    let url = replaced.values.pointer("/resources/db/URL").and_then(Value::as_str).ok_or("a fixture has a URL")?;
    PgConnection::connect(url).await?.close().await?;
    former.leave().await?;
    next.leave().await
}

// --- [RESOURCES]

#[rstest]
#[case::for_its_app(RECEIPTS)]
#[case::app_only_sends(SENT.queue())]
#[case::app_only_receives(RECEIVED.queue())]
#[tokio::test]
async fn a_message_commits_with_the_rows_of_its_database_and_reaches_the_test(#[case] queue: Resource<Queue>) -> Result<(), Box<dyn Error>> {
    let shop = engine()?.fixture((DB, queue)).await?;
    let (db, receipts) = &*shop;
    let mut app = PgConnection::connect(&db.url).await?;
    sqlx::raw_sql("CREATE TABLE orders (id integer PRIMARY KEY)").execute(&mut app).await?;
    let mut declined = app.begin().await?;
    sqlx::raw_sql("INSERT INTO orders VALUES (17)").execute(&mut *declined).await?;
    receipts.send(&mut *declined, &NewJob::new(&17)?).await?;
    declined.rollback().await?;
    let mut placed = app.begin().await?;
    sqlx::raw_sql("INSERT INTO orders VALUES (29)").execute(&mut *placed).await?;
    let sent = receipts.send(&mut *placed, &NewJob::new(&29)?).await?;
    placed.commit().await?;

    let worker = receipts.worker(WorkerConfig::default()).await?;
    let delivery = worker.poll(1).await?.ok_or("the worker stopped")?;
    let received = (delivery.envelope().lease.id, delivery.envelope().decode::<i32>()?);
    delivery.complete(Outcome::Completed).await?;
    worker.close().await?;
    assert_eq!((received, sqlx::query_scalar::<_, i32>("SELECT id FROM orders").fetch_all(&mut app).await?), ((sent, 29), vec![29]), "first message and all orders");
    Ok(())
}

#[tokio::test]
async fn fixtures_on_one_server_reach_their_own_keys_and_events_alone() -> Result<(), Box<dyn Error>> {
    let engine = engine()?;
    let lease = || engine.fixture((PAGES, CARTS, EVENTS)).into_future();
    let (mine, theirs) = tokio::join!(lease(), lease());
    let (mine, theirs) = (mine?, theirs?);
    let address = |(pages, carts, events): &(Cache, KeyValue, Stream)| Ok::<_, sqlx::Error>((pages.port, carts.port, events.url.parse::<PgConnectOptions>()?.get_port()));
    assert_eq!(address(&mine)?, address(&theirs)?, "servers of two fixtures at once");

    let keys = [[(&mine.0.url, &mine.0.prefix), (&theirs.0.url, &theirs.0.prefix)], [(&mine.1.url, &mine.1.prefix), (&theirs.1.url, &theirs.1.prefix)]];
    for [(url, prefix), (other_url, other_prefix)] in keys {
        let (own, other) = (redis::Client::open(&**url)?.get_multiplexed_async_connection().await?, redis::Client::open(&**other_url)?.get_multiplexed_async_connection().await?);
        let [key, other_key] = [prefix, other_prefix].map(|prefix| format!("{prefix}a"));
        call::<()>(&own, &["SET", &key, "mine"]).await?;
        assert_eq!((call::<String>(&own, &["GET", &key]).await?, call::<Option<String>>(&other, &["GET", &other_key]).await?), ("mine".to_owned(), None), "values at {key} and {other_key}");
        assert_eq!(call::<Option<String>>(&other, &["GET", &key]).await.map_err(|refused| refused.code().map(str::to_owned)), Err(Some("NOPERM".to_owned())), "{other_prefix} reads {key}");
    }

    let (own, other) = (mine.2.url.parse::<PgConnectOptions>()?, theirs.2.url.parse::<PgConnectOptions>()?);
    mine.2.send(&mut PgConnection::connect_with(&own).await?, &NewJob::new(&"opened")?).await?;
    let reader = mine.2.subscribe("reader", InitialPosition::Start, WorkerConfig::default()).await?;
    let event = reader.poll(1).await?.ok_or("the reader stopped")?;
    assert_eq!(event.envelope().decode::<&str>()?, "opened");
    event.complete(Outcome::Completed).await?;
    reader.close().await?;
    let intruding = sqlstate(PgConnection::connect_with(&other.database(own.get_database().unwrap_or_default())).await)?;
    assert_eq!(intruding.as_deref(), Some("42501"), "another fixture opens the database of the events");
    Ok(())
}

#[tokio::test]
async fn fixtures_on_one_object_store_reach_their_own_files_alone() -> Result<(), Box<dyn Error>> {
    let engine = engine()?;
    let lease = || engine.fixture(PHOTOS).into_future();
    let (mine, theirs) = tokio::join!(lease(), lease());
    let (mine, theirs) = (mine?, theirs?);
    assert_eq!(mine.endpoint, theirs.endpoint, "object stores of two fixtures at once");
    let (own, other) = (Files::open(&mine)?, Files::open(&theirs)?);
    own.write("mine").await?;
    assert_eq!([own.read(own.bucket).await, other.read(other.bucket).await, other.read(own.bucket).await], [Ok("mine".to_owned()), Err("NoSuchKey".to_owned()), Err("AccessDenied".to_owned())]);
    Ok(())
}

#[tokio::test]
async fn a_locked_bucket_keeps_its_first_contents_beside_one_that_takes_the_second() -> Result<(), Box<dyn Error>> {
    let shop = engine()?.fixture((CONTRACTS, PHOTOS)).await?;
    let (contracts, photos) = (Files::open(&shop.0)?, Files::open(&shop.1)?);
    contracts.write("first").await?;
    photos.write("first").await?;
    assert_eq!([contracts.write("second").await, photos.write("second").await], [Err("PreconditionFailed".to_owned()), Ok(())], "second write to the locked and the open bucket");
    assert_eq!([contracts.read(contracts.bucket).await, photos.read(photos.bucket).await], [Ok("first".to_owned()), Ok("second".to_owned())]);
    Ok(())
}

#[tokio::test]
async fn twenty_four_fixtures_at_once_each_get_a_copy_of_a_schema_with_three_hundred_tables() -> Result<(), Box<dyn Error>> {
    const STOCK: Resource<RelationalDatabase> = shop("ZIRBANA_DB", "db", r#"{"postgres":{"structure":"sql"}}"#);
    let project = tempfile::tempdir()?;
    fs_err::create_dir(project.path().join("sql"))?;
    (0..300).try_for_each(|index| fs_err::write(project.path().join(format!("sql/{index:03}.sql")), format!("CREATE TABLE stock_{index} (id bigint PRIMARY KEY, name text NOT NULL);")))?;
    let engine = Engine { directory: project.path().to_owned(), ..engine()? };
    let counted = join_all((0..24).map(async |_| {
        let stock = engine.fixture(STOCK).await?;
        let mut app = PgConnection::connect(&stock.url).await?;
        let tables = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_tables WHERE schemaname = 'public'").fetch_one(&mut app).await?;
        Ok::<_, Box<dyn Error>>((stock.database.clone(), tables))
    }));
    let counted = counted.await.into_iter().collect::<Result<BTreeSet<_>, _>>()?;
    assert_eq!(counted.into_iter().map(|(_, tables)| tables).counts(), HashMap::from([(300, 24)]), "tables in each database of its own");
    Ok(())
}

// --- [SERVERS]

#[rstest]
#[tokio::test]
async fn a_server_of_its_own_comes_back_at_its_address_with_what_was_committed(#[values(Ending::Stop, Ending::Crash)] ending: Ending) -> Result<(), Box<dyn Error>> {
    let shop = engine()?.fixture((DB, CARTS, CONTRACTS)).own().await?;
    let (db, carts, contracts) = &*shop;
    let mut writer = PgConnection::connect(&db.url).await?;
    sqlx::raw_sql("CREATE TABLE note (body text); INSERT INTO note VALUES ('committed')").execute(&mut writer).await?;
    sqlx::raw_sql("BEGIN; INSERT INTO note VALUES ('open')").execute(&mut writer).await?;
    let (server, cart) = (redis::Client::open(&*carts.url)?, format!("{}17", carts.prefix));
    let session = server.get_multiplexed_async_connection().await?;
    call::<()>(&session, &["SET", &cart, "committed"]).await?;
    let files = Files::open(contracts)?;
    files.write("committed").await?;
    match ending {
        Ending::Stop => {
            shop.stop(DB).await?;
            shop.stop(CARTS).await?;
            shop.stop(CONTRACTS).await?;
        }
        Ending::Crash => {
            shop.crash(DB).await?;
            shop.crash(CARTS).await?;
            shop.crash(CONTRACTS).await?;
        }
    }
    let ended = [writer.ping().await.is_err(), call::<String>(&session, &["GET", &cart]).await.is_err(), files.read(files.bucket).await.is_err()];
    assert_eq!(ended, [true; 3], "whether {ending:?} ended the sessions and the object store");
    shop.start(DB).await?;
    shop.start(CARTS).await?;
    shop.start(CONTRACTS).await?;
    let mut kept = vec![vec![files.read(files.bucket).await?], call::<Vec<String>>(&server.get_multiplexed_async_connection().await?, &["MGET", &cart]).await?];
    for url in [&db.url, &db.pool_url] {
        kept.push(sqlx::query_scalar("SELECT body FROM note").fetch_all(&mut PgConnection::connect(url).await?).await?);
    }
    assert_eq!(kept, vec![vec!["committed".to_owned()]; 4], "the contract at the first request, the cart, then the rows through the server and its pooler");
    Ok(shop.release().await?)
}

#[tokio::test]
async fn a_killed_session_process_ends_its_fixtures_and_the_next_one_gets_another() -> Result<(), Box<dyn Error>> {
    let (docker, home) = (local_docker().await?, home()?);
    let scope = own_home(&docker, home.path())?;
    let mut leases = session(home.path()).await?;
    let engine = engine_at(home.path(), home.path())?;
    let lost = engine.fixture(DB).await?;
    leases.kill().await?;
    assert_matches!(lost.release().await, Err(FixtureError::Ended { .. } | FixtureError::Refused { .. }));
    emptied(&docker, &scope).await?;
    let _again = session(home.path()).await?;
    let db = engine.fixture(DB).await?;
    Ok(PgConnection::connect(&db.url).await?.ping().await?)
}
