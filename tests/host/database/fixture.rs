use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::Stdio;

use bollard::query_parameters::{ListContainersOptions, RemoveContainerOptions};
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::Connection;
use sqlx::postgres::{PgConnectOptions, PgConnection};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::{Label, SessionHome, labelled};
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_session::client::Lease;

use super::server::sqlstate;
use crate::support::cleanup::Cleanup;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::{home, removed, session};

const ENGINE: &str = env!("CARGO_BIN_EXE_zirbana");
const DEADLINE: Duration = Duration::from_secs(90);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Given {
    handle: u64,
    values: Values,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
struct Values {
    host: String,
    port: String,
    user: String,
    password: String,
    database: String,
    url: String,
    pool_url: String,
    read_url: String,
    tls: String,
}

struct Console {
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl Console {
    fn new(child: &mut Child) -> io::Result<Self> {
        let input = child.stdin.take().ok_or_else(|| io::Error::other("missing child stdin"))?;
        let output = child.stdout.take().ok_or_else(|| io::Error::other("missing child stdout"))?;
        Ok(Self { input, output: BufReader::new(output).lines() })
    }

    async fn answer<T: DeserializeOwned>(&mut self) -> Result<T, Box<dyn Error>> {
        let line = timeout(DEADLINE, self.output.next_line()).await??.ok_or_else(|| io::Error::other("the peer closed before replying"))?;
        Ok(serde_json::from_str(&line)?)
    }
}

struct Attached {
    child: Child,
    console: Console,
    id: u64,
}

impl Attached {
    async fn start(home: &Path, folder: &Path, group: i32) -> Result<(Self, zirbana_document::session::Label), Box<dyn Error>> {
        let mut child = Command::new(ENGINE)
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
        let mut console = Console::new(&mut child)?;
        let label = serde_json::from_value(Self::result(console.answer().await?, 0)?)?;
        Ok((Self { child, console, id: 0 }, label))
    }

    fn result(answer: Value, id: u64) -> Result<Value, Box<dyn Error>> {
        assert_eq!((&answer["jsonrpc"], &answer["id"]), (&json!("2.0"), &json!(id)));
        assert!(answer.get("error").is_none(), "session refused request {id}: {:?}", answer.get("error"));
        Ok(answer.get("result").cloned().ok_or_else(|| io::Error::other(format!("session response {id} omitted result")))?)
    }

    async fn ask<T: DeserializeOwned>(&mut self, method: &str, params: Value) -> Result<T, Box<dyn Error>> {
        self.id += 1;
        let line = json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params });
        self.console.input.write_all(format!("{line}\n").as_bytes()).await?;
        Ok(serde_json::from_value(Self::result(self.console.answer().await?, self.id)?)?)
    }

    async fn fixture(&mut self, request: &Value, instance: &str) -> Result<Given, Box<dyn Error>> { self.ask("fixture", json!({ "request": request, "instance": instance })).await }

    async fn release(&mut self, handle: u64) -> Result<(), Box<dyn Error>> { self.ask("release", json!({ "handle": handle })).await }

    async fn close(self) -> Result<(), Box<dyn Error>> {
        let Self { mut child, console, .. } = self;
        drop(console);
        Ok(timeout(DEADLINE, child.wait()).await??.exit_ok()?)
    }
}

async fn listed(docker: &Docker, home: &SessionHome, label: &str) -> Result<BTreeMap<String, String>, bollard::errors::Error> {
    let home = home.to_string();
    let filters = Some([("label".to_owned(), vec![format!("{}={label}", Label::Session), format!("{}={home}", Label::Home)])].into());
    let containers = docker.list_containers(Some(ListContainersOptions { all: true, filters, ..ListContainersOptions::default() })).await?;
    Ok(containers
        .into_iter()
        .filter(|row| labelled(row.labels.as_ref(), Label::Session) == Some(label) && labelled(row.labels.as_ref(), Label::Home) == Some(home.as_str()))
        .filter_map(|row| row.names?.into_iter().next().zip(row.id))
        .map(|(name, id)| (name.trim_start_matches('/').to_owned(), id))
        .collect())
}

async fn identity(url: &str) -> Result<(String, String, String), sqlx::Error> {
    let mut connection = PgConnection::connect(url).await?;
    let value = sqlx::query_as("SELECT current_user::text, current_database()::text, current_setting('statement_timeout')").fetch_one(&mut connection).await?;
    connection.close().await?;
    Ok(value)
}

async fn presence(connection: &mut PgConnection, names: &Values) -> Result<(bool, bool, bool), sqlx::Error> {
    let reader = zirbana_document::catalog::postgres::engine_role(&names.database, zirbana_document::catalog::postgres::EngineRole::Reader);
    sqlx::query_as("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1), EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $2), EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $3)")
        .bind(&names.database)
        .bind(&names.user)
        .bind(reader)
        .fetch_one(connection)
        .await
}

#[tokio::test]
async fn shared_fixtures_copy_extensions_and_defaults_and_the_last_holder_releases_the_server() -> Result<(), Box<dyn Error>> {
    let home = home()?;
    let docker = local_docker().await?;
    let scope = SessionHome::new(EngineHome::User(home.path()))?;
    let cleanup = Cleanup::labelled(&docker, Label::Home, scope.to_string(), None);
    let mut session = session(home.path()).await?;
    let app = tempfile::tempdir()?;
    fs_err::tokio::create_dir_all(app.path().join("sql")).await?;
    fs_err::tokio::write(app.path().join("sql/notes.sql"), "CREATE TABLE notes (id bigint PRIMARY KEY, body text NOT NULL, embedding vector(3));").await?;
    let request = json!({ "postgres": { "extensions": ["vector"], "structure": "./sql", "settings": { "statement_timeout": "1137ms" } } });
    let (mut first, label) = Attached::start(home.path(), app.path(), 0).await?;
    let group = i32::try_from(first.child.id().ok_or_else(|| io::Error::other("no process group for session attach"))?)?;
    let (mut second, joined) = Attached::start(home.path(), app.path(), group).await?;
    assert_eq!(joined, label);
    let socket = kept(EngineHome::User(home.path()), Own::Socket { version: env!("CARGO_PKG_VERSION") });
    let holder = timeout(DEADLINE, Lease::hold(UnixStream::connect(socket).await?, &label)).await??;
    let (one, two) = tokio::try_join!(first.fixture(&request, "shared"), second.fixture(&request, "shared"))?;
    let (one_names, two_names) = (&one.values, &two.values);
    assert_ne!(one_names.database, two_names.database);
    assert_eq!((&one_names.host[..], &one_names.port, &one_names.tls[..]), ("127.0.0.1", &two_names.port, "false"));
    let options: PgConnectOptions = one_names.url.parse()?;
    assert_eq!(
        (options.get_host(), options.get_port().to_string(), options.get_username(), options.get_database()),
        (&one_names.host[..], one_names.port.clone(), &one_names.user[..], Some(&one_names.database[..]))
    );
    let servers = listed(&docker, &scope, label.as_ref()).await?;
    assert_eq!(servers.len(), 2);

    let mut mine = PgConnection::connect_with(&options.password(&one_names.password)).await?;
    let mut other = PgConnection::connect(&two_names.url).await?;
    for data in [one_names, two_names] {
        let expected = (data.user.clone(), data.database.clone(), "1137ms".to_owned());
        assert_eq!(identity(&data.url).await?, expected);
        assert_eq!(identity(&data.pool_url).await?, expected);
    }
    let vector = sqlx::query_scalar::<_, f64>("INSERT INTO notes VALUES (7, 'private', '[1,2,3]') RETURNING embedding <-> '[1,2,7]'::vector").fetch_one(&mut mine).await?;
    assert_eq!(vector, 4.0);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM notes").fetch_one(&mut other).await?, 0);
    let mut reader = PgConnection::connect(&one_names.read_url).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT body FROM notes WHERE id = 7").fetch_one(&mut reader).await?, "private");
    let denied = sqlstate(sqlx::query("UPDATE notes SET body = 'rewritten'").execute(&mut reader).await)?;
    assert_eq!(denied.as_deref(), Some("25006"));
    reader.close().await?;
    let template = sqlx::query_as::<_, (bool, bool)>("SELECT datistemplate, datallowconn FROM pg_database WHERE datname = $1")
        .bind(one_names.database.rsplit_once('_').map(|(template, _)| template))
        .fetch_one(&mut other)
        .await?;
    assert_eq!(template, (true, false));

    let own = first.fixture(&json!({ "postgres": {} }), "own").await?;
    let dedicated = listed(&docker, &scope, label.as_ref()).await?;
    assert_eq!(dedicated.len(), 4);
    assert_ne!(own.values.port, one_names.port);
    assert_eq!(identity(&own.values.pool_url).await?.1, own.values.database);
    first.release(own.handle).await?;
    assert_eq!(listed(&docker, &scope, label.as_ref()).await?, servers);
    let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut mine).await?;
    let active = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1)";
    assert!(sqlx::query_scalar::<_, bool>(active).bind(pid).fetch_one(&mut other).await?);
    assert_eq!(presence(&mut other, one_names).await?, (true, true, true));
    first.release(one.handle).await?;
    assert_eq!(presence(&mut other, one_names).await?, (false, false, false));
    assert!(!sqlx::query_scalar::<_, bool>(active).bind(pid).fetch_one(&mut other).await?);
    first.close().await?;

    assert_eq!(identity(&two_names.pool_url).await?.1, two_names.database);
    kill_process_group(Pid::from_raw(group).ok_or_else(|| io::Error::other("invalid session process group"))?, Signal::KILL).map_err(io::Error::from)?;
    assert_eq!(timeout(DEADLINE, second.child.wait()).await??.code(), None);
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT current_database()::text").fetch_one(&mut other).await?, two_names.database);
    other.close().await?;
    drop(holder);
    removed(&docker, servers.into_values().collect()).await?;
    assert!(listed(&docker, &scope, label.as_ref()).await?.is_empty());
    timeout(DEADLINE, session.wait()).await??.exit_ok()?;
    Ok(cleanup.closed().await?)
}

#[derive(Deserialize)]
struct Printed {
    url: String,
    pool_url: String,
    database: String,
    port: u16,
    tls: bool,
}

#[tokio::test]
async fn typescript_await_using_releases_its_database_while_a_sibling_stays_connected() -> Result<(), Box<dyn Error>> {
    const SCRIPT: &str = "
import { postgres } from 'zirbana';
import { fixture } from 'zirbana/test';
import { createInterface } from 'node:readline';

const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const describe = db => ({ url: db.url, pool_url: db.poolUrl, database: db.database, port: db.port, tls: db.tls });
await using survivor = await fixture(postgres({ extensions: ['vector'] }));
{
    await using scoped = await fixture(postgres({ extensions: ['vector'] }));
    console.log(JSON.stringify([describe(scoped), describe(survivor)]));
    await lines.next();
}
console.log(JSON.stringify('released'));
await lines.next();
";
    let home = home()?;
    let docker = local_docker().await?;
    let scope = SessionHome::new(EngineHome::User(home.path()))?;
    let cleanup = Cleanup::labelled(&docker, Label::Home, scope.to_string(), None);
    let project = tempfile::tempdir()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("packages/javascript/zirbana");
    let package = project.path().join("node_modules/zirbana");
    let platform = project.path().join("node_modules/@zirbana").join(cfg_select! {
        all(target_os = "macos", target_arch = "aarch64") => "cli-darwin-arm64",
        all(target_os = "macos", target_arch = "x86_64") => "cli-darwin-x64",
        all(target_os = "linux", target_arch = "aarch64") => "cli-linux-arm64",
        _ => "cli-linux-x64",
    });
    fs_err::tokio::create_dir_all(&package).await?;
    fs_err::tokio::create_dir_all(&platform).await?;
    fs_err::tokio::copy(source.join("package.json"), package.join("package.json")).await?;
    fs_err::tokio::symlink(ENGINE, platform.join("zirbana")).await?;
    fs_err::tokio::write(project.path().join("fixture.mjs"), SCRIPT).await?;
    let mut compiler = Command::new("pnpm");
    compiler
        .current_dir(root)
        .args(["exec", "tsc", "--project"])
        .arg(source.join("tsconfig.json"))
        .arg("--outDir")
        .arg(package.join("dist"))
        .arg("--tsBuildInfoFile")
        .arg(project.path().join("package.tsbuildinfo"))
        .kill_on_drop(true);
    let compiled = timeout(DEADLINE, compiler.output()).await??;
    assert!(compiled.status.success(), "{}{}", String::from_utf8_lossy(&compiled.stdout), String::from_utf8_lossy(&compiled.stderr));
    let mut session = session(home.path()).await?;
    let mut test = Command::new("node")
        .arg("fixture.mjs")
        .env("HOME", home.path())
        .env("DOCKER_HOST", docker_host()?)
        .current_dir(&project)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let mut console = Console::new(&mut test)?;
    let [given, control]: [Printed; 2] = console.answer().await?;
    assert_ne!(given.database, control.database);
    assert_eq!((given.port, given.tls), (control.port, false));
    let mut scoped = PgConnection::connect(&given.pool_url).await?;
    let mut survivor = PgConnection::connect(&control.url).await?;
    let vector = "SELECT current_database()::text, '[2,3]'::vector <-> '[2,8]'::vector";
    assert_eq!(sqlx::query_as::<_, (String, f64)>(vector).fetch_one(&mut scoped).await?, (given.database.clone(), 5.0));
    let exists = "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)";
    assert!(sqlx::query_scalar::<_, bool>(exists).bind(&given.database).fetch_one(&mut survivor).await?);
    scoped.close().await?;
    console.input.write_all(b"\n").await?;
    assert_eq!(console.answer::<String>().await?, "released");
    assert!(!sqlx::query_scalar::<_, bool>(exists).bind(&given.database).fetch_one(&mut survivor).await?);
    assert_eq!(sqlx::query_as::<_, (String, f64)>(vector).fetch_one(&mut survivor).await?, (control.database, 5.0));
    survivor.close().await?;
    console.input.write_all(b"\n").await?;
    drop(console);
    timeout(DEADLINE, test.wait()).await??.exit_ok()?;
    timeout(DEADLINE, session.wait()).await??.exit_ok()?;
    Ok(cleanup.closed().await?)
}

#[tokio::test]
async fn a_shared_server_with_a_missing_pooler_replaces_both_members() -> Result<(), Box<dyn Error>> {
    let home = home()?;
    let docker = local_docker().await?;
    let scope = SessionHome::new(EngineHome::User(home.path()))?;
    let cleanup = Cleanup::labelled(&docker, Label::Home, scope.to_string(), None);
    let mut session = session(home.path()).await?;
    let app = tempfile::tempdir()?;
    let (mut attached, label) = Attached::start(home.path(), app.path(), 0).await?;
    let request = json!({ "postgres": { "settings": { "statement_timeout": "249ms" } } });
    let first = attached.fixture(&request, "shared").await?;
    assert_eq!(identity(&first.values.pool_url).await?.2, "249ms");
    attached.release(first.handle).await?;
    let before = listed(&docker, &scope, label.as_ref()).await?;
    let pooler = before.iter().find_map(|(name, id)| name.ends_with("-pgbouncer").then_some(id)).ok_or_else(|| io::Error::other("no pooler to remove"))?;
    docker.remove_container(pooler, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await?;
    assert_eq!(listed(&docker, &scope, label.as_ref()).await?.len(), 1);

    let second = attached.fixture(&request, "shared").await?;
    let after = listed(&docker, &scope, label.as_ref()).await?;
    assert_eq!(before.keys().collect::<Vec<_>>(), after.keys().collect::<Vec<_>>());
    assert_eq!(after.len(), 2);
    assert!(after.values().all(|id| !before.values().any(|old| old == id)), "both containers belong to the replacement");
    let expected = (second.values.user.clone(), second.values.database.clone(), "249ms".to_owned());
    assert_eq!(identity(&second.values.url).await?, expected);
    assert_eq!(identity(&second.values.pool_url).await?, expected);
    attached.release(second.handle).await?;
    attached.close().await?;
    removed(&docker, after.into_values().collect()).await?;
    timeout(DEADLINE, session.wait()).await??.exit_ok()?;
    Ok(cleanup.closed().await?)
}
