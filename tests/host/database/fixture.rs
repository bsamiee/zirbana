use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use bollard::query_parameters::{EventsOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions};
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
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Join, Lines, join};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;
use zirbana::app::App;
use zirbana_configuration::Target;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::projects::Owner;
use zirbana_docker::{Docker, Label, Project};
use zirbana_faults::{Fault, Line, wire};
use zirbana_leases::{Client, Isolation, Lease, LeaseError, LeaseRequest};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{self, Configuration, Fixture, FixtureDatabase};
use zirbana_postgres::installation::POOLER;
use zirbana_postgres::schema::Declaration;
use zirbana_registry::PinnedImage;

use super::server::{login, sqlstate};
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::{ENGINE, home, own_home, session, session_on, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

const TYPESCRIPT: [&str; 2] = ["node", concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/host/fixtures/borrow.ts")];
const PYTHON: [&str; 2] = [concat!(env!("CARGO_MANIFEST_DIR"), "/../.venv/bin/python"), concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/host/fixtures/borrow.py")];
const SCHEMA: &str = "CREATE TABLE note (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, body text NOT NULL, place vector(3));";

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
        Self::piped(command.process_group(group).stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?)
    }

    fn piped(mut child: Child) -> io::Result<Self> {
        let (input, output) = child.stdin.take().zip(child.stdout.take()).ok_or_else(|| io::Error::other("the borrower opened no streams"))?;
        Ok(Self { child, input, output: BufReader::new(output).lines() })
    }

    async fn hold(home: &Path, directory: &Path, endpoint: &str) -> Result<Self, Box<dyn Error>> {
        let mut borrower = Self::piped(Holder::spawn(home, directory, endpoint)?)?;
        borrower.answer::<Value>().await?;
        Ok(borrower)
    }

    async fn send(&mut self, message: Value) -> io::Result<()> { self.input.write_all(format!("{message}\n").as_bytes()).await }

    async fn answer<T: DeserializeOwned>(&mut self) -> Result<T, Box<dyn Error>> {
        let line = self.output.next_line().await?.ok_or("a borrower ended before it answered")?;
        Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&line))?)
    }

    async fn leave(&mut self) -> io::Result<()> { self.input.write_all(b"\n").await }
}

struct Holder {
    child: Child,
    client: Client<Join<ChildStdout, ChildStdin>>,
}

impl Holder {
    fn spawn(home: &Path, directory: &Path, endpoint: &str) -> io::Result<Child> {
        Command::new(ENGINE).args(["internal", "hold"]).current_dir(directory).env("HOME", home).env("DOCKER_HOST", endpoint).stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()
    }

    async fn start(home: &Path) -> Result<Self, Box<dyn Error>> {
        let mut child = Self::spawn(home, home, &docker_host()?)?;
        let (output, input) = child.stdout.take().zip(child.stdin.take()).ok_or("the engine opened no streams")?;
        let (client, _) = Client::attach(join(output, input), const { NonZero::new(1 << 20).unwrap() }).await?;
        Ok(Self { child, client })
    }

    async fn acquire(&mut self, instance: Isolation) -> Result<Lease<HashMap<String, String>>, LeaseError> {
        self.client.acquire([LeaseRequest { request: json!({"postgres": {}}), instance, ttl_ms: None }]).await?.pop().unwrap_or(Err(LeaseError::Closed))
    }

    async fn leave(mut self) -> Result<(), Box<dyn Error>> {
        drop(self.client);
        Ok(self.child.wait().await?.exit_ok()?)
    }
}

async fn standing(docker: &Docker, home: &str) -> Result<Vec<String>, bollard::errors::Error> {
    let filters = Some(HashMap::from([("label".to_owned(), vec![format!("{}={home}", NAMESPACE.key(Label::Home))]), ("name".to_owned(), vec!["fixture".to_owned()])]));
    let containers = docker.api().list_containers(Some(ListContainersOptions { all: true, filters: filters.clone(), ..ListContainersOptions::default() })).await?;
    let networks = docker.api().list_networks(Some(ListNetworksOptions { filters: filters.clone() })).await?;
    let volumes = docker.api().list_volumes(Some(ListVolumesOptions { filters })).await?.volumes.unwrap_or_default();
    let named = containers.into_iter().filter_map(|held| held.names?.into_iter().next()).chain(networks.into_iter().filter_map(|held| held.name));
    Ok(named.chain(volumes.into_iter().map(|held| held.name)).collect())
}

struct Library {
    docker: Docker,
    project: Project,
    image: PinnedImage,
    home: String,
}

impl Library {
    async fn new(home: &Path) -> Result<Self, Box<dyn Error>> {
        let (docker, image) = (local_docker().await?, ServiceEngine::Postgres.image());
        let owner = Owner { home: own_home(&docker, home)?, session: "library".to_owned(), engine: "tests".to_owned() };
        let (own, project) = (owner.home.clone(), Project::new(NAMESPACE, unique("fixture")).owned_by(owner));
        Ok(Self { docker, project, image: PinnedImage::new(&image.reference, image.digest.clone(), None), home: own })
    }

    async fn lease(&self, declared: &FixtureDatabase<'_>, isolation: docker::Isolation<'_>) -> Result<Fixture, PostgresError> {
        Box::pin(Fixture::lease(&self.docker, &self.project, &Configuration { image: self.image.clone(), .. }, declared, isolation)).await
    }
}

async fn read<T>(fixture: &Fixture, port: NonZero<u16>, query: &'static str) -> Result<T, sqlx::Error>
where T: for<'row> sqlx::Decode<'row, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin {
    let mut session = login(port, &fixture.database, &fixture.password, &fixture.database).await?;
    let held = sqlx::query_scalar(query).fetch_one(&mut session).await?;
    session.close().await?;
    Ok(held)
}

#[derive(Debug, Clone, Copy)]
enum Ending {
    Stop,
    Crash,
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::through_a_link(&["repo"], false, "link/apps/api/bin", "repo")]
#[case::nested_definition(&["repo", "repo/worktree"], false, "repo/worktree/apps/api", "repo/worktree")]
#[case::registered_checkout(&["repo"], true, "repo/worktree/apps/api", "repo")]
#[case::no_project(&[], false, "repo/apps/api", "repo/apps/api")]
#[tokio::test]
async fn fixture_errors_name_the_request_and_the_nearest_schema(#[case] roots: &[&str], #[case] removed: bool, #[case] working: &str, #[case] read_from: &str) -> Result<(), Box<dyn Error>> {
    let (home, project) = (home()?, tempfile::TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?);
    let tree = fs_err::canonicalize(project.path())?;
    fs_err::create_dir_all(tree.join("repo/apps/api/bin"))?;
    fs_err::create_dir_all(tree.join("repo/worktree/apps/api"))?;
    fs_err::os::unix::fs::symlink(tree.join("repo"), tree.join("link"))?;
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
    let mut borrower = Borrower::hold(home.path(), &tree.join(working), &docker_host()?).await?;
    let params = [
        json!({ "request": { "postgres": { "structure": "absent" } } }),
        json!({ "request": { "postgres": { "bogus": true } } }),
        json!({ "request": { "cache": {} }, "instance": "every" }),
        json!({ "request": { "stream": {} } }),
    ];
    for (id, request) in iter::zip(1.., &params) {
        borrower.send(json!({"jsonrpc":"2.0","id":id,"method":"fixture","params":request})).await?;
    }
    let mut answers = BTreeMap::new();
    for _ in params {
        let answer = borrower.answer::<Value>().await?;
        let id = answer.get("id").and_then(Value::as_u64).ok_or("missing request ID")?;
        answers.insert(id, answer.get("error").cloned().ok_or("missing fixture error")?);
    }
    drop(borrower.input);
    borrower.child.wait().await?.exit_ok()?;
    let path = format!("`{}`", tree.join(read_from).join("absent").display());
    let field = |id, key| answers.get(&id).and_then(|answer| answer.get(key));
    assert!(field(1, "message").and_then(Value::as_str).is_some_and(|message| message.contains(&path)), "{path}: {answers:?}");
    assert_eq!([1, 2, 3, 4].map(|id| field(id, "code").and_then(Value::as_i64)), [-32603, -32602, -32602, -32603].map(Some));
    assert_eq!([2, 3, 4].map(|id| field(id, "data").cloned().unwrap_or_default()), [json!("request.postgres"), json!("instance"), Value::Null]);
    Ok(())
}

#[rstest]
#[case::cancelled(true)]
#[case::input_closed(false)]
#[tokio::test]
async fn a_withdrawn_fixture_waits_for_no_image(#[case] cancel: bool) -> Result<(), Box<dyn Error>> {
    let (docker, home) = (local_docker().await?, home()?);
    let socket = home.path().join("relay.sock");
    let line = Arc::new(Line::new(Fault::Held, 0));
    let _proxy = wire::http(&socket, docker.host().local_socket().ok_or("missing Docker socket")?, &line, |_, uri| uri.path().contains("/images/"))?;
    let relay = Docker::connect(zirbana_docker::Host::socket(&socket))?;
    let _server = session_on(home.path(), &relay, false).await?;
    let mut borrower = Borrower::hold(home.path(), home.path(), &format!("unix://{}", socket.display())).await?;
    borrower.send(json!({"jsonrpc":"2.0","id":1,"method":"fixture","params":{"request":{"postgres":{}},"instance":"own"}})).await?;
    assert_eq!(line.until_killed(borrower.answer::<Value>()).await.transpose()?, None);
    let withdrawal = async {
        if cancel {
            borrower.send(json!({"jsonrpc":"2.0","method":"$/cancel","params":{"id":1}})).await?;
            assert_eq!(borrower.answer::<Value>().await?.pointer("/error/code").and_then(Value::as_i64), Some(-32800));
        }
        drop(borrower.input);
        Ok::<_, Box<dyn Error>>(borrower.child.wait().await?.exit_ok()?)
    };
    timeout(Duration::from_secs(10), withdrawal).await?
}

#[tokio::test]
async fn borrowers_share_a_server_and_no_row_and_the_last_one_killed_leaves_nothing() -> Result<(), Box<dyn Error>> {
    let (docker, home, project) = (local_docker().await?, home()?, tempfile::tempdir()?);
    let scope = own_home(&docker, home.path())?;
    let mut leases = session(home.path()).await?;
    let postgres = json!({"extensions": ["vector"], "structure": "./sql", "settings": {"statement_timeout": "1137ms"}});
    let app = serde_path_to_error::deserialize::<_, App>(json!({"id": "app:shop", "source": {"node": {"path": "./shop"}}, "resources": {"db": {"postgres": postgres}}}))?;
    fs_err::write(project.path().join("resources.ts"), Target::TypeScript.render(&app))?;
    fs_err::write(project.path().join("resources.py"), Target::Python.render(&app))?;
    fs_err::create_dir_all(project.path().join("shop/sql"))?;
    fs_err::write(project.path().join("shop/sql/note.sql"), SCHEMA)?;
    let start = |program, instance, group| Borrower::start((project.path(), home.path()), program, instance, group);

    let mut first = start(TYPESCRIPT, "shared", 0)?;
    let group = first.child.id().and_then(|id| i32::try_from(id).ok()).and_then(Pid::from_raw).ok_or("the first borrower ended at once")?;
    let mut second = start(PYTHON, "own", group.as_raw_pid())?;
    let (one, two) = tokio::join!(first.answer::<[Borrowed; 2]>(), second.answer::<[Borrowed; 2]>());
    let ([scoped, kept], [own, other]) = (one?, two?);
    let shared = [&scoped, &kept, &other];
    assert_eq!((shared.map(|database| database.port), standing(&docker, &scope).await?.len()), ([kept.port; 3], 6), "ports, then two servers, two poolers and two networks");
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
    assert_eq!(scoped.objects(&mut observer).await?, (1, 2), "database and roles of {} while it is borrowed", scoped.name);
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
#[case::while_its_network_is_new(1)]
#[case::while_its_server_is_new(2)]
#[case::while_its_server_starts(3)]
#[tokio::test]
async fn a_server_withdrawn_before_it_is_granted_is_gone_when_its_engine_ends_though_the_session_lives_on(#[case] objects: usize) -> Result<(), Box<dyn Error>> {
    let (docker, home) = (local_docker().await?, home()?);
    let scope = own_home(&docker, home.path())?;
    let _leases = session(home.path()).await?;
    let (staying, mut leaving) = (Holder::start(home.path()).await?, Holder::start(home.path()).await?);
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
        granted = leaving.acquire(Isolation::Exclusive) => return Err(format!("{granted:?} before {objects} objects stood").into()),
    }
    leaving.leave().await?;
    assert_eq!(standing(&docker, &scope).await?, Vec::<String>::new(), "what the withdrawn fixture left beside a session that lives on");
    staying.leave().await
}

#[tokio::test]
async fn databases_withdrawn_at_any_moment_of_their_copy_leave_a_shared_server() -> Result<(), Box<dyn Error>> {
    let (docker, home) = (local_docker().await?, home()?);
    own_home(&docker, home.path())?;
    let _leases = session(home.path()).await?;
    let (mut staying, mut leaving) = (Holder::start(home.path()).await?, Holder::start(home.path()).await?);
    let kept = staying.acquire(Isolation::Shared).await?;
    let mut observer = PgConnection::connect(kept.values.get("URL").ok_or("a fixture has a URL")?).await?;
    let held = "SELECT (SELECT array_agg(datname::text ORDER BY datname) FROM pg_database), (SELECT array_agg(rolname::text ORDER BY rolname) FROM pg_roles)";
    let before = sqlx::query_as::<_, (Vec<String>, Vec<String>)>(held).fetch_one(&mut observer).await?;
    let mut withdrawn = 0;
    let granted = loop {
        match timeout(Duration::from_millis(10 * withdrawn), leaving.acquire(Isolation::Shared)).await {
            Ok(granted) => break granted?,
            Err(_) => withdrawn += 1,
        }
    };
    leaving.client.return_lease(granted.handle).await?;
    leaving.leave().await?;
    let after = sqlx::query_as::<_, (Vec<String>, Vec<String>)>(held).fetch_one(&mut observer).await?;
    assert_eq!(after, before, "databases and roles after {withdrawn} withdrawals");
    observer.close().await?;
    staying.leave().await
}

#[tokio::test]
async fn twenty_four_leases_at_once_of_a_schema_with_three_hundred_tables_each_get_a_copy() -> Result<(), Box<dyn Error>> {
    let home = home()?;
    let library = Library::new(home.path()).await?;
    let table = |index| (PathBuf::from(format!("{index:03}.sql")), format!("CREATE TABLE stock_{index} (id bigint PRIMARY KEY, name text NOT NULL);").into_bytes());
    let files = (0..300).map(table).collect::<BTreeMap<_, _>>();
    let schema = Declaration { files: &files, allowed_hazards: const { &BTreeSet::new() }, .. };
    let (declared, lock) = (FixtureDatabase { name: "stock", schema: Some(schema), .. }, home.path().join("lock"));
    let leased = join_all(iter::repeat_with(|| library.lease(&declared, docker::Isolation::Shared { lock: &lock })).take(24)).await;
    let mut fixtures = leased.into_iter().collect::<Result<Vec<_>, _>>()?;
    let counted = join_all(fixtures.iter().map(async |fixture| {
        let tables = read::<i64>(fixture, fixture.ports.server, "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'").await?;
        Ok::<_, sqlx::Error>((fixture.database.clone(), tables))
    }));
    let counted = counted.await.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
    assert_eq!(counted.into_values().counts(), HashMap::from([(300, 24)]), "tables in each database of its own");
    let stopped = fixtures.first().ok_or("no lease was granted")?.stop().await;
    assert!(matches!(stopped, Err(PostgresError::Refused { .. })), "{stopped:?} for a server that others share and that holds its data in memory");
    Ok(join_all(fixtures.iter_mut().map(Fixture::release)).await.into_iter().collect::<Result<(), _>>()?)
}

#[rstest]
#[tokio::test]
async fn a_durable_server_comes_back_with_what_was_committed_and_leaves_nothing_after_its_release(#[values(Ending::Stop, Ending::Crash)] ending: Ending) -> Result<(), Box<dyn Error>> {
    let home = home()?;
    let library = Library::new(home.path()).await?;
    let mut fixture = library.lease(&FixtureDatabase { name: "shop", .. }, docker::Isolation::Durable).await?;
    let mut writer = login(fixture.ports.server, &fixture.database, &fixture.password, &fixture.database).await?;
    sqlx::raw_sql("CREATE TABLE note (body text); INSERT INTO note VALUES ('committed')").execute(&mut writer).await?;
    sqlx::raw_sql("BEGIN; INSERT INTO note VALUES ('open')").execute(&mut writer).await?;
    match ending {
        Ending::Stop => fixture.stop().await?,
        Ending::Crash => fixture.crash().await?,
    }
    let ended = writer.ping().await;
    fixture.start().await?;
    let mut kept = Vec::new();
    for port in [fixture.ports.server, fixture.ports.pooler] {
        kept.push(read::<Vec<String>>(&fixture, port, "SELECT array_agg(body) FROM note").await?);
    }
    assert_eq!((ended.is_err(), kept), (true, vec![vec!["committed".to_owned()]; 2]), "whether {ending:?} ended the open session, then the rows through the server and its pooler");
    fixture.release().await?;
    assert_eq!(standing(&library.docker, &library.home).await?, Vec::<String>::new(), "containers, networks and volumes after the release");
    Ok(())
}
