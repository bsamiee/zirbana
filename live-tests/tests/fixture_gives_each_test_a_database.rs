use core::assert_matches;
use core::num::{NonZero, TryFromIntError};
use core::time::Duration;
use std::io;
use std::path::Path;
use std::process::Stdio;

use bollard::Docker;
use bollard::query_parameters::{ListContainersOptions, RemoveContainerOptions};
use cargo_metadata::camino::Utf8PathBuf;
use futures::future;
use nonempty_collections::NEVec;
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::Connection as _;
use sqlx::postgres::PgConnection;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::{self, Instant};
use zirbana_document::Os;
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::reached;
use zirbana_drivers::docker::sweep::removed;
use zirbana_plan::folder::EngineHome;
use zirbana_planner::docker::{Label, endpoint};

use crate::support::endpoint::guested;
use crate::support::{built, home};

const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    _ => Os::Linux,
};

#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Postgres(#[from] sqlx::Error),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Process(#[from] TryFromIntError),
    #[error("the label's objects were not all removed: {0:?}")]
    Removed(NEVec<DriverError>),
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
    Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(line))?)
}

struct Attached {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    id: u64,
}

impl Attached {
    async fn started(engine: &Utf8PathBuf, home: &Path, folder: &Path, group: i32) -> Result<(Self, String), Untried> {
        let mut child = Command::new(engine.as_std_path())
            .args(["session", "attach"])
            .env("HOME", home)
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

async fn awaited<T>(seconds: u64, read: impl AsyncFn() -> Result<T, Untried>, holds: impl Fn(&T) -> bool) -> Result<T, Untried> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut last = read().await?;
    while !holds(&last) && Instant::now() <= deadline {
        time::sleep(Duration::from_millis(500)).await;
        last = read().await?;
    }
    Ok(last)
}

async fn listening(folder: &Path) -> Result<bool, Untried> {
    let socket = folder.join(format!("session/{}.sock", env!("CARGO_PKG_VERSION")));
    awaited(100, async || Ok(fs_err::tokio::try_exists(&socket).await?), |held| !*held).await
}

async fn listed(docker: &Docker, label: Option<&str>) -> Result<Vec<(String, Option<String>)>, Untried> {
    let filter = label.map_or_else(|| ("name".to_owned(), vec!["zirbana.fixture.".to_owned()]), |label| ("label".to_owned(), vec![format!("{}={label}", Label::Session)]));
    let listed = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some([filter].into()), ..ListContainersOptions::default() })).await?;
    let mut names = listed
        .into_iter()
        .flat_map(|container| {
            let held = container.labels.and_then(|labels| labels.get(&Label::Session.to_string()).cloned());
            container.names.unwrap_or_default().into_iter().map(move |name| (name.trim_start_matches('/').to_owned(), held.clone()))
        })
        .collect::<Vec<_>>();
    names.sort();
    Ok(names)
}

#[tokio::test]
async fn fixture_gives_each_test_a_database_from_one_template_and_a_killed_run_leaves_nothing() -> Result<(), Untried> {
    const STRUCTURE: &str = "CREATE TABLE notes (id bigint PRIMARY KEY, body text NOT NULL, embedding vector(3));\n";
    let (engine, socket) = (built("zirbana", &["--package", "zirbana-cli"], []).await?, guested().await?);
    let (home, folder) = home(&socket).await?;
    let docker = reached(&endpoint(SYSTEM, EngineHome::User(home.path())))?;
    let app = tempfile::tempdir()?;
    fs_err::tokio::create_dir_all(app.path().join("sql")).await?;
    fs_err::tokio::write(app.path().join("sql/1.sql"), STRUCTURE).await?;
    let request = json!({ "postgres": { "extensions": ["vector"], "structure": "./sql" } });
    let (mut first, label) = Attached::started(&engine, home.path(), app.path(), 0).await?;
    let held = async || Ok(listed(&docker, Some(&label)).await?.into_iter().map(|(name, _)| name).collect::<Vec<_>>());
    let run = async {
        let group = i32::try_from(first.child.id().ok_or(Untried::Ended(Program::Attach))?)?;
        let (mut second, joined) = Attached::started(&engine, home.path(), app.path(), group).await?;
        let (one, two) = tokio::join!(first.fixture(&request, "shared"), second.fixture(&request, "shared"));
        let (one, two) = (one?, two?);
        let servers = held().await?;
        let (mut mine, mut other) = (PgConnection::connect(&one.values.url).await?, PgConnection::connect(&two.values.url).await?);
        sqlx::query("INSERT INTO notes VALUES (1, 'one', '[1,2,3]')").execute(&mut mine).await?;
        let counted = "SELECT count(*) FROM notes";
        let counts = [sqlx::query_scalar::<_, i64>(counted).fetch_one(&mut mine).await?, sqlx::query_scalar::<_, i64>(counted).fetch_one(&mut other).await?];
        let pooled = (logged(&one.values.pool_url).await, logged(&one.values.read_url).await);
        let marked = "SELECT datistemplate, datallowconn FROM pg_database WHERE datname = $1";
        let template = sqlx::query_as::<_, (bool, bool)>(marked).bind(one.values.database.rsplit_once('_').map(|(template, _)| template)).fetch_one(&mut other).await?;
        mine.close().await?;
        let own = first.fixture(&json!({ "postgres": {} }), "own").await?;
        let owned = (held().await?.len(), logged(&own.values.url).await, own.values.port != one.values.port);
        first.release(own.handle).await?;
        let unowned = awaited(10, held, |names| *names == servers).await?;
        first.release(one.handle).await?;
        let left = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_database WHERE datname = $1").bind(&one.values.database).fetch_one(&mut other).await?;
        let released = (logged(&one.values.url).await, left);
        kill_process_group(Pid::from_raw(group).ok_or(Untried::Ended(Program::Attach))?, Signal::KILL).map_err(io::Error::from)?;
        let killed = Instant::now();
        let gone = awaited(20, held, Vec::is_empty).await?;
        Ok::<_, Untried>((joined, one, two, servers, counts, pooled, template, owned, unowned, released, gone, killed.elapsed()))
    }
    .await;
    let cleared = removed(&docker, &label, NonZero::<usize>::MIN).await;
    let idle = listening(&folder).await;
    drop(home);
    let (joined, one, two, servers, counts, pooled, template, owned, unowned, released, gone, after) = run?;
    cleared.map_err(Untried::Removed)?;
    let server = format!("zirbana.fixture.{label}.postgres");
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
    assert!(!idle?, "the session process ends idle");
    Ok(())
}

#[tokio::test]
async fn typescript_test_takes_its_fixture_under_await_using_and_its_scope_releases_it() -> Result<(), Untried> {
    const TEST: &str = "
import { fixture } from 'zirbana/test';
import { postgres } from 'zirbana';
import { createInterface } from 'node:readline';

const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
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
    let (engine, socket) = (built("zirbana", &["--package", "zirbana-cli"], []).await?, guested().await?);
    let (home, folder) = home(&socket).await?;
    let docker = reached(&endpoint(SYSTEM, EngineHome::User(home.path())))?;
    let project = tempfile::tempdir()?;
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("../packages/javascript/zirbana");
    let installed = project.path().join("node_modules/zirbana");
    fs_err::tokio::create_dir_all(&installed).await?;
    fs_err::tokio::copy(package.join("package.json"), installed.join("package.json")).await?;
    let copied = Command::new("cp").arg("-R").arg(package.join("dist")).arg(&installed).status().await?;
    let platform = project.path().join(format!("node_modules/@zirbana/cli-{PLATFORM}"));
    fs_err::tokio::create_dir_all(&platform).await?;
    fs_err::tokio::write(platform.join("package.json"), json!({ "name": format!("@zirbana/cli-{PLATFORM}"), "version": "0.0.0" }).to_string()).await?;
    fs_err::tokio::symlink(engine.as_std_path(), platform.join("zirbana")).await?;
    fs_err::tokio::write(project.path().join("package.json"), json!({ "type": "module" }).to_string()).await?;
    fs_err::tokio::write(project.path().join("db.test.ts"), TEST).await?;
    let mut test = Command::new("node")
        .arg("db.test.ts")
        .env("HOME", home.path())
        .current_dir(project.path())
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let run = async {
        copied.exit_ok().map_err(io::Error::other)?;
        let (mut input, mut output) = (test.stdin.take().ok_or(Untried::Ended(Program::Node))?, BufReader::new(test.stdout.take().ok_or(Untried::Ended(Program::Node))?).lines());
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
    let cleared = async {
        let held = listed(&docker, None).await?;
        let failed =
            future::join_all(held.iter().filter_map(|(_, label)| label.as_deref()).map(|label| removed(&docker, label, NonZero::<usize>::MIN))).await.into_iter().filter_map(Result::err).flatten();
        NEVec::try_from_vec(failed.collect()).map_or(Ok(()), |failures| Err(Untried::Removed(failures)))
    }
    .await;
    let idle = listening(&folder).await;
    drop(home);
    let (given, during, said, after, status) = run?;
    cleared?;
    assert!(given.database.starts_with("t_") && given.port > 0, "the fixture answers an object its interface accepts, its port a number: {given:?}");
    assert_matches!(during, Ok(1), "the fixture's URL logs in");
    assert_eq!((said.as_deref(), status.success()), (Some("released"), true), "the test ends its scope and exits 0");
    assert_matches!(after, Err(sqlx::Error::Database(_)), "the end of an `await using` scope releases the fixture");
    assert!(!idle?, "the session process ends idle");
    Ok(())
}

#[tokio::test]
async fn shared_server_found_without_its_pooler_is_made_again_whole() -> Result<(), Untried> {
    let (engine, socket) = (built("zirbana", &["--package", "zirbana-cli"], []).await?, guested().await?);
    let (home, folder) = home(&socket).await?;
    let docker = reached(&endpoint(SYSTEM, EngineHome::User(home.path())))?;
    let app = tempfile::tempdir()?;
    let request = json!({ "postgres": {} });
    let (mut attached, label) = Attached::started(&engine, home.path(), app.path(), 0).await?;
    let server = format!("zirbana.fixture.{label}.postgres");
    let run = async {
        let first = attached.fixture(&request, "shared").await?;
        attached.release(first.handle).await?;
        docker.remove_container(&format!("{server}-pgbouncer"), Some(RemoveContainerOptions { force: true, ..RemoveContainerOptions::default() })).await?;
        let second = attached.fixture(&request, "shared").await?;
        let servers = listed(&docker, Some(&label)).await?.into_iter().map(|(name, _)| name).collect::<Vec<_>>();
        let pooled = logged(&second.values.pool_url).await;
        attached.release(second.handle).await?;
        Ok::<_, Untried>((servers, pooled))
    }
    .await;
    drop(attached);
    let cleared = removed(&docker, &label, NonZero::<usize>::MIN).await;
    let idle = listening(&folder).await;
    drop(home);
    let (servers, pooled) = run?;
    cleared.map_err(Untried::Removed)?;
    assert_eq!(servers, [server.clone(), format!("{server}-pgbouncer")], "a server whose pooler is gone is removed and made again with its pooler");
    assert_matches!(pooled, Ok(1), "the server made again logs in through its pooler");
    assert!(!idle?, "the session process ends idle");
    Ok(())
}
