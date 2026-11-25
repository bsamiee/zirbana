//! Slice S12 of `docs/research/phase-06-plan.md` and trial [37] of `docs/ARCHITECTURE.md` section 09, run as the built engine: two `zirbana
//! session attach` of one test run each take `fixture` of one PostgreSQL request, and each gets a fresh database copied from one template that
//! holds the request's extensions and its structure, on one server of the run, `zirbana.fixture.<label>.postgres`, reached directly and through
//! `PgBouncer`; `instance: 'own'` gives a server of its own, which `release` removes, and `release` of a copy drops it; and once the run's process
//! group is killed, the session process removes every object of its label (`SHAPE.md` section 06, decisions 56, 247, 289, 290, 338, 363, 475,
//! and 476). A TypeScript test run by Node 26 takes its fixture through `zirbana/test` under `await using`, which releases it at its scope's end.
//!
//! Docker of this computer is the daemon of the `docker` program's current context, Colima's on a Mac, whose socket the engine's endpoint under a
//! home of its own in the system's temporary folder links to, and the member's image is the one `image` names, pulled or built. Every object of a
//! case's label is removed on every path out, and each case waits for its session process to end idle before its home goes.

use core::assert_matches;
use core::num::TryFromIntError;
use core::time::Duration;
use std::io;
use std::path::Path;
use std::process::Stdio;

use bollard::Docker;
use bollard::query_parameters::ListContainersOptions;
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
use zirbana_drivers::docker::removal::removed;
use zirbana_drivers::docker::{DriverError, reached};
use zirbana_planner::access::endpoint;
use zirbana_planner::docker::SESSION;
use zirbana_types::Os;

use crate::support::{built, home, socket};

/// The system of this computer, which places the engine's endpoint.
const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    _ => Os::Linux,
};

/// What a case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Postgres(#[from] sqlx::Error),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Process(#[from] TryFromIntError),
    #[error("the label's objects were not all removed: {0:?}")]
    Removed(NEVec<DriverError>),
    /// A request answered by its error, or with no result.
    #[error("`{method}` was answered with no result: {fault:?}")]
    Answered { method: &'static str, fault: Option<Fault> },
    /// A process that closed its output, or ended, before the case read what it awaited.
    #[error("{0:?} ended before the case read it")]
    Ended(Program),
}

/// A program a case reads.
#[derive(Debug)]
enum Program {
    Attach,
    Node,
}

/// One JSON-RPC 2.0 answer: its id, and its result or its error.
#[derive(Debug, Deserialize)]
struct Answer<T> {
    id: Option<u64>,
    result: Option<T>,
    error: Option<Fault>,
}

/// The error of an answer.
#[derive(Debug, Deserialize)]
struct Fault {
    #[expect(dead_code, reason = "Its `Debug` names the refusal of a failed case")]
    code: i64,
    #[expect(dead_code, reason = "Its `Debug` names the refusal of a failed case")]
    message: String,
}

/// A fixture's answer: the handle its `release` names, and each value by its property.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Given {
    handle: u64,
    values: Values,
}

/// Each value of a PostgreSQL fixture, by the property names of `SHAPE.md` section 05.1.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
struct Values {
    host: String,
    port: String,
    user: String,
    #[expect(dead_code, reason = "Decision 503: a fixture answers every property, which its URLs hold")]
    password: String,
    database: String,
    url: String,
    pool_url: String,
    read_url: String,
    tls: String,
}

/// What the TypeScript test prints of its fixture, its port a number.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Printed {
    url: String,
    database: String,
    port: u16,
}

/// One line of JSON decoded, failing at its path.
fn decoded<T>(line: &str) -> Result<T, Untried>
where T: DeserializeOwned {
    Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(line))?)
}

/// One `attach` the case talks to over its standard streams, and the id of its last request.
struct Attached {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    id: u64,
}

impl Attached {
    /// `attach` under `home` in the folder `folder`, in the process group `group`, a new one where it is 0, and the label it printed.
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

    /// The result of one request, `null` its absence, or its error as a failure.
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

    /// A fixture of `request` on `instance`.
    async fn fixture(&mut self, request: &Value, instance: &str) -> Result<Given, Untried> {
        self.asked("fixture", json!({ "request": request, "instance": instance })).await?.ok_or(Untried::Answered { method: "fixture", fault: None })
    }

    /// The release of the fixture of `handle`, answered `null`.
    async fn release(&mut self, handle: u64) -> Result<(), Untried> { self.asked::<()>("release", json!({ "handle": handle })).await.map(drop) }
}

/// A session at `url` and the one row it reads.
async fn logged(url: &str) -> Result<i32, sqlx::Error> { sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&mut PgConnection::connect(url).await?).await }

/// The last reading of `read` once `holds` passes, read each half second for at most `seconds`.
async fn awaited<T>(seconds: u64, read: impl AsyncFn() -> Result<T, Untried>, holds: impl Fn(&T) -> bool) -> Result<T, Untried> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut last = read().await?;
    while !holds(&last) && Instant::now() <= deadline {
        time::sleep(Duration::from_millis(500)).await;
        last = read().await?;
    }
    Ok(last)
}

/// Whether the session process under `folder` still listens once it ends idle, read until its socket file goes.
async fn listening(folder: &Path) -> Result<bool, Untried> {
    let socket = folder.join(format!("session/{}.sock", env!("CARGO_PKG_VERSION")));
    awaited(100, async || Ok(fs_err::tokio::try_exists(&socket).await?), |held| !*held).await
}

/// Docker's name of each container a session label holds, in byte order, or every fixture server's label where none is named.
async fn listed(docker: &Docker, label: Option<&str>) -> Result<Vec<(String, Option<String>)>, Untried> {
    let filter = label.map_or_else(|| ("name".to_owned(), vec!["zirbana.fixture.".to_owned()]), |label| ("label".to_owned(), vec![format!("{SESSION}={label}")]));
    let listed = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some([filter].into()), ..ListContainersOptions::default() })).await?;
    let mut names = listed
        .into_iter()
        .flat_map(|container| {
            let held = container.labels.and_then(|labels| labels.get(SESSION).cloned());
            container.names.unwrap_or_default().into_iter().map(move |name| (name.trim_start_matches('/').to_owned(), held.clone()))
        })
        .collect::<Vec<_>>();
    names.sort();
    Ok(names)
}

#[tokio::test]
async fn fixture_gives_each_test_a_database_from_one_template_and_a_killed_run_leaves_nothing() -> Result<(), Untried> {
    /// The structure of the case's request: one table holding a vector, which only the template's extension makes.
    const STRUCTURE: &str = "CREATE TABLE notes (id bigint PRIMARY KEY, body text NOT NULL, embedding vector(3));\n";
    let (engine, socket) = (built("zirbana", &["--package", "zirbana-cli"], []).await?, socket().await?);
    let (home, folder) = home(&socket).await?;
    let docker = reached(&endpoint(SYSTEM, &folder))?;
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
        // Each copy holds the template's table and extension, and a row one test writes the other never reads.
        let (mut mine, mut other) = (PgConnection::connect(&one.values.url).await?, PgConnection::connect(&two.values.url).await?);
        sqlx::query("INSERT INTO notes VALUES (1, 'one', '[1,2,3]')").execute(&mut mine).await?;
        let counted = "SELECT count(*) FROM notes";
        let counts = [sqlx::query_scalar::<_, i64>(counted).fetch_one(&mut mine).await?, sqlx::query_scalar::<_, i64>(counted).fetch_one(&mut other).await?];
        let pooled = (logged(&one.values.pool_url).await, logged(&one.values.read_url).await);
        let marked = "SELECT datistemplate, datallowconn FROM pg_database WHERE datname = $1";
        let template = sqlx::query_as::<_, (bool, bool)>(marked).bind(one.values.database.rsplit_once('_').map(|(template, _)| template)).fetch_one(&mut other).await?;
        mine.close().await?;
        // `own` starts a server of its own beside the run's, and its release removes it.
        let own = first.fixture(&json!({ "postgres": {} }), "own").await?;
        let owned = (held().await?.len(), logged(&own.values.url).await, own.values.port != one.values.port);
        first.release(own.handle).await?;
        let unowned = awaited(10, held, |names| *names == servers).await?;
        // A released copy is dropped, its login refused, while the other stays.
        first.release(one.handle).await?;
        let left = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_database WHERE datname = $1").bind(&one.values.database).fetch_one(&mut other).await?;
        let released = (logged(&one.values.url).await, left);
        // The run's processes end at once, as a killed test run does, and the session process removes what their label held.
        kill_process_group(Pid::from_raw(group).ok_or(Untried::Ended(Program::Attach))?, Signal::KILL).map_err(io::Error::from)?;
        let killed = Instant::now();
        let gone = awaited(20, held, Vec::is_empty).await?;
        Ok::<_, Untried>((joined, one, two, servers, counts, pooled, template, owned, unowned, released, gone, killed.elapsed()))
    }
    .await;
    let cleared = removed(&docker, &label).await;
    let idle = listening(&folder).await;
    drop(home);
    let (joined, one, two, servers, counts, pooled, template, owned, unowned, released, gone, after) = run?;
    cleared.map_err(Untried::Removed)?;
    let server = format!("zirbana.fixture.{label}.postgres");
    assert_eq!(joined, label, "decisions 246 and 534: two attach of one runner and group hold one label");
    assert_ne!(one.values.database, two.values.database, "decision 289: each test takes a copy of its own");
    assert_eq!((one.values.user.as_str(), one.values.host.as_str()), (one.values.database.as_str(), "127.0.0.1"), "decision 289: each copy's owner is its own role");
    assert_eq!(servers, [server.clone(), format!("{server}-pgbouncer")], "decision 476: one server and its pooler serve the run");
    assert_eq!(counts, [1, 0], "decisions 289 and 338: each copy holds the template's structure and its own rows");
    assert_matches!(pooled, (Ok(1), Ok(1)), "decisions 269 and 628: a copy's login passes through `PgBouncer` and as its read-only URL");
    assert_eq!(one.values.tls, "false", "decision 628: a fixture on this computer takes no TLS");
    assert_eq!(template, (true, false), "decision 289: the template is marked `IS_TEMPLATE true ALLOW_CONNECTIONS false`");
    assert_matches!(owned, (4, Ok(1), true), "decision 56: `own` starts a server of its own");
    assert_eq!(unowned, servers, "decision 475: `release` of `own` removes its server");
    assert_matches!(released, (Err(sqlx::Error::Database(_)), 0), "decisions 278 and 289: `release` drops its copy `WITH (FORCE)`");
    assert!(gone.is_empty() && after <= Duration::from_secs(20), "decisions 247 and 248: a killed run leaves nothing, {after:?} after its kill: {gone:?}");
    assert!(!idle?, "decision 247: the session process ends idle");
    Ok(())
}

#[tokio::test]
async fn typescript_test_takes_its_fixture_under_await_using_and_its_scope_releases_it() -> Result<(), Untried> {
    /// A test of Node 26, which strips its types: it prints its fixture's URL and database, waits for a line, ends the fixture's scope, prints
    /// once its release is answered, and waits for its input to close.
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
    /// The platform package's name of this computer, in Node's words (`process.platform`, `process.arch`).
    const PLATFORM: &str = cfg_select! {
        all(target_os = "macos", target_arch = "aarch64") => "darwin-arm64",
        all(target_os = "linux", target_arch = "aarch64") => "linux-arm64",
        _ => "linux-x64",
    };
    let (engine, socket) = (built("zirbana", &["--package", "zirbana-cli"], []).await?, socket().await?);
    let (home, folder) = home(&socket).await?;
    let docker = reached(&endpoint(SYSTEM, &folder))?;
    let project = tempfile::tempdir()?;
    // The declaring package as it publishes, and a platform package around the built engine, as npm installs both.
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
        // Its input closes after its second line, which ends the reader the test holds open.
        input.write_all(b"\n").await?;
        drop(input);
        Ok::<_, Untried>((given, during, said, after, test.wait().await?))
    }
    .await;
    let cleared = async {
        let held = listed(&docker, None).await?;
        let failed = future::join_all(held.iter().filter_map(|(_, label)| label.as_deref()).map(|label| removed(&docker, label))).await.into_iter().filter_map(Result::err).flatten();
        NEVec::try_from_vec(failed.collect()).map_or(Ok(()), |failures| Err(Untried::Removed(failures)))
    }
    .await;
    let idle = listening(&folder).await;
    drop(home);
    let (given, during, said, after, status) = run?;
    cleared?;
    assert!(given.database.starts_with("t_") && given.port > 0, "decision 503: the fixture answers an object its interface accepts, its port a number: {given:?}");
    assert_matches!(during, Ok(1), "decision 503: the fixture's URL logs in");
    assert_eq!((said.as_deref(), status.success()), (Some("released"), true), "decision 475: the test ends its scope and exits 0");
    assert_matches!(after, Err(sqlx::Error::Database(_)), "decision 475: the end of an `await using` scope releases the fixture");
    assert!(!idle?, "decision 247: the session process ends idle");
    Ok(())
}
