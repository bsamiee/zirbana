use core::assert_matches;
use core::num::TryFromIntError;
use core::time::Duration;
use std::io;
use std::path::Path;
use std::process::Stdio;

use bollard::Docker;
use bollard::query_parameters::{ListContainersOptions, RemoveContainerOptions};
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::Connection;
use sqlx::postgres::PgConnection;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::{self, Instant};
use zirbana_docker::{DockerError, Label, SessionHome, labelled};
use zirbana_document::{Category, instance};
use zirbana_plan::EngineHome;

use crate::support::endpoint::docker_host;
use crate::support::{Cleanup, home, local_docker, removed, session};

#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error(transparent)]
    Engine(#[from] DockerError),
    #[error(transparent)]
    Postgres(#[from] sqlx::Error),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Process(#[from] TryFromIntError),
    #[error("`{method}` was answered with no result: {fault:?}")]
    Answered { method: &'static str, fault: Option<Fault> },
    #[error("{0:?} ended before the case read it")]
    Ended(Program),
}

#[derive(Debug)]
enum Program {
    Attach,
    Node,
}

#[derive(Debug, Deserialize)]
struct Answer<T> {
    id: Option<u64>,
    result: Option<T>,
    error: Option<Fault>,
}

#[derive(Debug, Deserialize)]
struct Fault {
    #[expect(dead_code, reason = "Its `Debug` names the refusal of a failed case")]
    code: i64,
    #[expect(dead_code, reason = "Its `Debug` names the refusal of a failed case")]
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Given {
    handle: u64,
    values: Values,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
struct Values {
    host: String,
    port: String,
    user: String,
    #[expect(dead_code, reason = "A fixture answers every property, which its URLs hold")]
    password: String,
    database: String,
    url: String,
    pool_url: String,
    read_url: String,
    tls: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Printed {
    url: String,
    database: String,
    port: u16,
}

fn decoded<T>(line: &str) -> Result<T, Untried>
where T: DeserializeOwned {
    Ok(zirbana_document::read(line.as_bytes())?)
}

struct Attached {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    id: u64,
}

impl Attached {
    async fn started(engine: &Path, home: &Path, folder: &Path, group: i32) -> Result<(Self, String), Untried> {
        let mut child = Command::new(engine)
            .args(["session", "attach"])
            .env("HOME", home)
            .env("DOCKER_HOST", docker_host()?)
            .current_dir(folder)
            .process_group(group)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let (input, output) = (child.stdin.take().ok_or(Untried::Ended(Program::Attach))?, child.stdout.take().ok_or(Untried::Ended(Program::Attach))?);
        let mut output = BufReader::new(output).lines();
        let Answer { id: _, result, error } = decoded::<Answer<String>>(&output.next_line().await?.ok_or(Untried::Ended(Program::Attach))?)?;
        let label = result.ok_or(Untried::Answered { method: "hold", fault: error })?;
        Ok((Self { child, input, output, id: 0 }, label))
    }

    async fn asked<T>(&mut self, method: &'static str, params: Value) -> Result<Option<T>, Untried>
    where T: DeserializeOwned {
        self.id += 1;
        let line = json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params });
        self.input.write_all(format!("{line}\n").as_bytes()).await?;
        let answer = decoded::<Answer<T>>(&self.output.next_line().await?.ok_or(Untried::Ended(Program::Attach))?)?;
        match answer {
            Answer { id: Some(id), result, error: None } if id == self.id => Ok(result),
            Answer { id: _, result: _, error } => Err(Untried::Answered { method, fault: error }),
        }
    }

    async fn fixture(&mut self, request: &Value, instance: &str) -> Result<Given, Untried> {
        self.asked("fixture", json!({ "request": request, "instance": instance })).await?.ok_or(Untried::Answered { method: "fixture", fault: None })
    }

    async fn release(&mut self, handle: u64) -> Result<(), Untried> { self.asked::<()>("release", json!({ "handle": handle })).await.map(drop) }
}

async fn logged(url: &str) -> Result<i32, sqlx::Error> { sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&mut PgConnection::connect(url).await?).await }

async fn idle(child: &mut Child) -> io::Result<()> { time::timeout(Duration::from_secs(20), child.wait()).await.map_err(io::Error::from)??.exit_ok().map_err(io::Error::other) }

async fn listed(docker: &Docker, home: &SessionHome, label: &str) -> Result<Vec<String>, Untried> {
    let home = home.to_string();
    let filters = Some([("label".to_owned(), vec![format!("{}={label}", Label::Session), format!("{}={home}", Label::Home)])].into());
    let listed = docker.list_containers(Some(ListContainersOptions { all: true, filters, ..ListContainersOptions::default() })).await?;
    let owned =
        |container: &bollard::models::ContainerSummary| labelled(container.labels.as_ref(), Label::Session) == Some(label) && labelled(container.labels.as_ref(), Label::Home) == Some(home.as_str());
    let mut names = listed.into_iter().filter(owned).flat_map(|container| container.names.unwrap_or_default()).map(|name| name.trim_start_matches('/').to_owned()).collect::<Vec<_>>();
    names.sort();
    Ok(names)
}

#[tokio::test]
async fn fixture_gives_each_test_a_database_from_one_template_and_a_killed_run_leaves_nothing() -> Result<(), Untried> {
    const STRUCTURE: &str = "CREATE TABLE notes (id bigint PRIMARY KEY, body text NOT NULL, embedding vector(3));\n";
    let (engine, (home, _folder)) = (Path::new(env!("CARGO_BIN_EXE_zirbana")), home().await?);
    let docker = local_docker().await?;
    let scope = SessionHome::new(EngineHome::User(home.path()))?;
    let cleanup = Cleanup::labelled(&docker, Label::Home, scope.to_string(), None);
    let mut session = session(home.path()).await?;
    let app = tempfile::tempdir()?;
    fs_err::tokio::create_dir_all(app.path().join("sql")).await?;
    fs_err::tokio::write(app.path().join("sql/1.sql"), STRUCTURE).await?;
    let request = json!({ "postgres": { "extensions": ["vector"], "structure": "./sql" } });
    let (mut first, label) = Attached::started(engine, home.path(), app.path(), 0).await?;
    let run = async {
        let group = i32::try_from(first.child.id().ok_or(Untried::Ended(Program::Attach))?)?;
        let (mut second, joined) = Attached::started(engine, home.path(), app.path(), group).await?;
        let (one, two) = tokio::join!(first.fixture(&request, "shared"), second.fixture(&request, "shared"));
        let (one, two) = (one?, two?);
        let servers = listed(&docker, &scope, &label).await?;
        let (mut mine, mut other) = (PgConnection::connect(&one.values.url).await?, PgConnection::connect(&two.values.url).await?);
        sqlx::query("INSERT INTO notes VALUES (1, 'one', '[1,2,3]')").execute(&mut mine).await?;
        let counted = "SELECT count(*) FROM notes";
        let counts = [sqlx::query_scalar::<_, i64>(counted).fetch_one(&mut mine).await?, sqlx::query_scalar::<_, i64>(counted).fetch_one(&mut other).await?];
        let pooled = (logged(&one.values.pool_url).await, logged(&one.values.read_url).await);
        let marked = "SELECT datistemplate, datallowconn FROM pg_database WHERE datname = $1";
        let template = sqlx::query_as::<_, (bool, bool)>(marked).bind(one.values.database.rsplit_once('_').map(|(template, _)| template)).fetch_one(&mut other).await?;
        mine.close().await?;
        let own = first.fixture(&json!({ "postgres": {} }), "own").await?;
        let owned = (listed(&docker, &scope, &label).await?.len(), logged(&own.values.url).await, own.values.port != one.values.port);
        first.release(own.handle).await?;
        let unowned = listed(&docker, &scope, &label).await?;
        first.release(one.handle).await?;
        let left = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_database WHERE datname = $1").bind(&one.values.database).fetch_one(&mut other).await?;
        let released = (logged(&one.values.url).await, left);
        kill_process_group(Pid::from_raw(group).ok_or(Untried::Ended(Program::Attach))?, Signal::KILL).map_err(io::Error::from)?;
        let killed = Instant::now();
        removed(&docker, servers.clone()).await?;
        let gone = listed(&docker, &scope, &label).await?;
        Ok::<_, Untried>((joined, one, two, servers, counts, pooled, template, owned, unowned, released, gone, killed.elapsed()))
    }
    .await;
    drop(first);
    let idle = idle(&mut session).await;
    let stopped = session.kill().await;
    let cleared = cleanup.closed().await;
    let (joined, one, two, servers, counts, pooled, template, owned, unowned, released, gone, after) = run?;
    cleared?;
    stopped?;
    let server = format!("zirbana.fixture.{label}.{scope}.{}", instance(Category::RelationalDatabase));
    assert_eq!(joined, label, "two attach of one runner and group hold one label");
    assert_ne!(one.values.database, two.values.database, "each test takes a copy of its own");
    assert_eq!((one.values.user.as_str(), one.values.host.as_str()), (one.values.database.as_str(), "127.0.0.1"), "each copy's owner is its own role");
    assert_eq!(servers, [server.clone(), format!("{server}-pgbouncer")], "one server and its pooler serve the run");
    assert_eq!(counts, [1, 0], "each copy holds the template's structure and its own rows");
    assert_matches!(pooled, (Ok(1), Ok(1)), "a copy's login passes through `PgBouncer` and as its read-only URL");
    assert_eq!(one.values.tls, "false", "a fixture on this computer takes no TLS");
    assert_eq!(template, (true, false), "the template is marked `IS_TEMPLATE true ALLOW_CONNECTIONS false`");
    assert_matches!(owned, (4, Ok(1), true), "`own` starts a server of its own");
    assert_eq!(unowned, servers, "`release` of `own` removes its server");
    assert_matches!(released, (Err(sqlx::Error::Database(_)), 0), "`release` drops its copy `WITH (FORCE)`");
    assert!(gone.is_empty() && after <= Duration::from_secs(20), "a killed run leaves nothing, {after:?} after its kill: {gone:?}");
    idle?;
    Ok(())
}

#[tokio::test]
async fn typescript_test_takes_its_fixture_under_await_using_and_its_scope_releases_it() -> Result<(), Untried> {
    const TEST: &str = "
import { fixture } from './test.ts';
import { postgres } from './generated/zirbana.ts';
import { executable } from './kernel.ts';
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';

const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const attached = spawn(executable(), ['session', 'attach'], { stdio: ['pipe', 'pipe', 'inherit'] });
const answers = createInterface({ input: attached.stdout })[Symbol.asyncIterator]();
console.log((await answers.next()).value);
attached.stdin.end();
await lines.next();
{
    await using db = await fixture(postgres({ extensions: ['vector'] }));
    const port: number = db.port;
    console.log(JSON.stringify({ url: db.url, database: db.database, port }));
    await lines.next();
}
console.log('released');
await lines.next();
";
    const PLATFORM: &str = cfg_select! {
        all(target_os = "macos", target_arch = "aarch64") => "darwin-arm64",
        all(target_os = "linux", target_arch = "aarch64") => "linux-arm64",
        _ => "linux-x64",
    };
    let (engine, (home, _folder)) = (Path::new(env!("CARGO_BIN_EXE_zirbana")), home().await?);
    let docker = local_docker().await?;
    let scope = SessionHome::new(EngineHome::User(home.path()))?;
    let cleanup = Cleanup::labelled(&docker, Label::Home, scope.to_string(), None);
    let mut session = session(home.path()).await?;
    let project = tempfile::tempdir()?;
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("packages/javascript/zirbana");
    fs_err::tokio::create_dir_all(project.path().join("generated")).await?;
    for file in ["package.json", "test.ts", "kernel.ts", "generated/zirbana.ts"] {
        fs_err::tokio::copy(package.join(file), project.path().join(file)).await?;
    }
    let platform = project.path().join(format!("node_modules/@zirbana/cli-{PLATFORM}"));
    fs_err::tokio::create_dir_all(&platform).await?;
    fs_err::tokio::write(platform.join("package.json"), json!({ "name": format!("@zirbana/cli-{PLATFORM}"), "version": "0.0.0" }).to_string()).await?;
    fs_err::tokio::symlink(engine, platform.join("zirbana")).await?;
    fs_err::tokio::write(project.path().join("db.test.ts"), TEST).await?;
    let mut test = Command::new("node")
        .arg("db.test.ts")
        .env("HOME", home.path())
        .env("DOCKER_HOST", docker_host()?)
        .current_dir(&project)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let (mut input, mut output) = (test.stdin.take().ok_or(Untried::Ended(Program::Node))?, BufReader::new(test.stdout.take().ok_or(Untried::Ended(Program::Node))?).lines());
    let label = decoded::<Answer<String>>(&output.next_line().await?.ok_or(Untried::Ended(Program::Node))?)?;
    drop(label.result.ok_or(Untried::Answered { method: "hold", fault: label.error })?);
    let run = async {
        input.write_all(b"\n").await?;
        let given = decoded::<Printed>(&output.next_line().await?.ok_or(Untried::Ended(Program::Node))?)?;
        let during = logged(&given.url).await;
        input.write_all(b"\n").await?;
        let said = output.next_line().await?;
        let after = logged(&given.url).await;
        input.write_all(b"\n").await?;
        drop(input);
        Ok::<_, Untried>((given, during, said, after, test.wait().await?))
    }
    .await;
    drop(test);
    let idle = idle(&mut session).await;
    let stopped = session.kill().await;
    let cleared = cleanup.closed().await;
    let (given, during, said, after, status) = run?;
    cleared?;
    stopped?;
    assert!(given.database.starts_with("t_") && given.port > 0, "the fixture answers an object its interface accepts, its port a number: {given:?}");
    assert_matches!(during, Ok(1), "the fixture's URL logs in");
    assert_eq!((said.as_deref(), status.success()), (Some("released"), true), "the test ends its scope and exits 0");
    assert_matches!(after, Err(sqlx::Error::Database(_)), "the end of an `await using` scope releases the fixture");
    idle?;
    Ok(())
}

#[tokio::test]
async fn shared_server_found_without_its_pooler_is_made_again_whole() -> Result<(), Untried> {
    let (engine, (home, _folder)) = (Path::new(env!("CARGO_BIN_EXE_zirbana")), home().await?);
    let docker = local_docker().await?;
    let scope = SessionHome::new(EngineHome::User(home.path()))?;
    let cleanup = Cleanup::labelled(&docker, Label::Home, scope.to_string(), None);
    let mut session = session(home.path()).await?;
    let app = tempfile::tempdir()?;
    let request = json!({ "postgres": {} });
    let (mut attached, label) = Attached::started(engine, home.path(), app.path(), 0).await?;
    let server = format!("zirbana.fixture.{label}.{scope}.{}", instance(Category::RelationalDatabase));
    let run = async {
        let first = attached.fixture(&request, "shared").await?;
        attached.release(first.handle).await?;
        docker.remove_container(&format!("{server}-pgbouncer"), Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await?;
        let second = attached.fixture(&request, "shared").await?;
        let servers = listed(&docker, &scope, &label).await?;
        let pooled = logged(&second.values.pool_url).await;
        attached.release(second.handle).await?;
        Ok::<_, Untried>((servers, pooled))
    }
    .await;
    drop(attached);
    let idle = idle(&mut session).await;
    let stopped = session.kill().await;
    let cleared = cleanup.closed().await;
    let (servers, pooled) = run?;
    cleared?;
    stopped?;
    assert_eq!(servers, [server.clone(), format!("{server}-pgbouncer")], "a server whose pooler is gone is removed and made again with its pooler");
    assert_matches!(pooled, Ok(1), "the server made again logs in through its pooler");
    idle?;
    Ok(())
}
