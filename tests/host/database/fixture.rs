use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;

use bollard::query_parameters::{ListContainersOptions, RemoveContainerOptions};
use rstest::rstest;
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
use zirbana_configuration::Target;
use zirbana_deployment::host::Engine;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::ownership::{NAMESPACE, home_identity, labelled};
use zirbana_docker::{Docker, Label};
use zirbana_leases::Client;
use zirbana_placement::postgres::{EngineRole, POOLER, engine_role};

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
        Ok(zirbana::decoding::read(line.as_bytes())?)
    }
}

struct Attached {
    child: Child,
    console: Console,
    id: u64,
}

impl Attached {
    async fn start(home: &Path, folder: &Path, group: i32) -> Result<(Self, zirbana_leases::LeaseKey), Box<dyn Error>> {
        let mut child = Command::new(ENGINE)
            .args(["internal", "hold"])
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
        let label = Self::result(&console.answer().await?, 0)?;
        Ok((Self { child, console, id: 0 }, label))
    }

    fn result<T: DeserializeOwned>(answer: &Value, id: u64) -> Result<T, Box<dyn Error>> {
        assert_eq!((answer.get("jsonrpc"), answer.get("id")), (Some(&json!("2.0")), Some(&json!(id))), "the session answered another request");
        assert!(answer.get("error").is_none(), "session refused request {id}: {:?}", answer.get("error"));
        let result = answer.get("result").ok_or_else(|| io::Error::other(format!("session response {id} omitted result")))?;
        Ok(zirbana::decoding::read(result.to_string().as_bytes())?)
    }

    async fn ask<T: DeserializeOwned>(&mut self, method: &str, params: Value) -> Result<T, Box<dyn Error>> {
        self.id += 1;
        let line = json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params });
        self.console.input.write_all(format!("{line}\n").as_bytes()).await?;
        Self::result(&self.console.answer().await?, self.id)
    }

    async fn fixture(&mut self, request: &Value, instance: &str) -> Result<Given, Box<dyn Error>> { self.ask("fixture", json!({ "request": request, "instance": instance })).await }

    async fn release(&mut self, handle: u64) -> Result<(), Box<dyn Error>> { self.ask("release", json!({ "handle": handle })).await }

    async fn close(self) -> Result<(), Box<dyn Error>> {
        let Self { mut child, console, .. } = self;
        drop(console);
        Ok(timeout(DEADLINE, child.wait()).await??.exit_ok()?)
    }
}

async fn listed(docker: &Docker, home: &str, label: &str) -> Result<BTreeMap<String, String>, bollard::errors::Error> {
    let filters = Some([("label".to_owned(), vec![format!("{}={label}", NAMESPACE.key(Label::Session)), format!("{}={home}", NAMESPACE.key(Label::Home))])].into());
    let containers = docker.api().list_containers(Some(ListContainersOptions { all: true, filters, ..ListContainersOptions::default() })).await?;
    Ok(containers
        .into_iter()
        .filter(|row| labelled(row.labels.as_ref(), Label::Session) == Some(label) && labelled(row.labels.as_ref(), Label::Home) == Some(home))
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

async fn presence(connection: &mut PgConnection, names: &Values) -> Result<(bool, bool, bool, bool), sqlx::Error> {
    let reader = engine_role(&names.database, EngineRole::Reader);
    let owner = engine_role(&names.database, EngineRole::Migrator);
    sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1), EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $2),
                EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $3), EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $4)",
    )
    .bind(&names.database)
    .bind(&names.user)
    .bind(reader)
    .bind(owner)
    .fetch_one(connection)
    .await
}

#[tokio::test]
async fn shared_fixtures_copy_extensions_and_defaults_and_the_last_holder_releases_the_server() -> Result<(), Box<dyn Error>> {
    let home = home()?;
    let docker = local_docker().await?;
    let scope = home_identity(EngineHome::User(home.path()))?;
    let cleanup = Cleanup::labelled(&docker, Label::Home, scope.clone(), None);
    let mut session = session(home.path()).await?;
    let app = tempfile::tempdir()?;
    fs_err::tokio::create_dir_all(app.path().join("sql")).await?;
    fs_err::tokio::write(app.path().join("sql/notes.sql"), "CREATE TABLE notes (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, body text NOT NULL, embedding vector(3));").await?;
    let request = json!({ "postgres": { "extensions": ["vector"], "structure": "./sql", "settings": { "statement_timeout": "1137ms" } } });
    let (mut first, label) = Attached::start(home.path(), app.path(), 0).await?;
    let group = i32::try_from(first.child.id().ok_or_else(|| io::Error::other("no process group for session attach"))?)?;
    let (mut second, joined) = Attached::start(home.path(), app.path(), group).await?;
    assert_eq!(joined, label);
    let socket = EngineHome::User(home.path()).path(Location::Socket { version: &Engine::read(env!("CARGO_BIN_EXE_zirbana").into())?.version });
    let mut holder = Client::new(UnixStream::connect(socket).await?);
    timeout(DEADLINE, holder.hold(&label, None)).await??;
    let (one, two) = tokio::join!(first.fixture(&request, "shared"), second.fixture(&request, "shared"));
    let (one, two) = (one?, two?);
    let (one_names, two_names) = (&one.values, &two.values);
    assert_ne!(one_names.database, two_names.database);
    assert_eq!((one_names.host.as_str(), &one_names.port, one_names.tls.as_str()), ("127.0.0.1", &two_names.port, "false"));
    let options: PgConnectOptions = one_names.url.parse()?;
    assert_eq!(
        (options.get_host(), options.get_port().to_string(), options.get_username(), options.get_database()),
        (one_names.host.as_str(), one_names.port.clone(), one_names.user.as_str(), Some(one_names.database.as_str()))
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
    let insert = "INSERT INTO notes (body, embedding) VALUES ($1, '[1,2,3]') RETURNING id, embedding <-> '[1,2,7]'::vector";
    let private = sqlx::query_as::<_, (i64, f64)>(insert).bind("private").fetch_one(&mut mine).await?;
    let sibling = sqlx::query_as::<_, (i64, f64)>(insert).bind("sibling").fetch_one(&mut other).await?;
    assert_eq!((private, sibling), ((1, 4.0), (1, 4.0)), "both copies have independent identity sequences and the extension operator");
    let grantees =
        sqlx::query_scalar::<_, String>("SELECT DISTINCT pg_get_userbyid(a.grantee)::text FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a WHERE c.oid = 'notes'::regclass ORDER BY 1")
            .fetch_all(&mut mine)
            .await?;
    assert_eq!(grantees, [one_names.user.clone(), engine_role(&one_names.database, EngineRole::Migrator), engine_role(&one_names.database, EngineRole::Reader)]);
    let denied = sqlstate(sqlx::query("ALTER TABLE notes ADD COLUMN archived boolean DEFAULT true").execute(&mut mine).await)?;
    assert_eq!(denied.as_deref(), Some("42501"));
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT body FROM notes").fetch_one(&mut other).await?, "sibling");
    let mut reader = PgConnection::connect(&one_names.read_url).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT body FROM notes").fetch_one(&mut reader).await?, "private");
    let write = sqlstate(sqlx::query("UPDATE notes SET body = 'rewritten'").execute(&mut reader).await)?;
    assert_eq!(write.as_deref(), Some("25006"));
    reader.close().await?;
    let templates =
        sqlx::query_as::<_, (bool, bool)>("SELECT datistemplate, datallowconn FROM pg_database WHERE datistemplate AND datname NOT IN ('template0', 'template1')").fetch_all(&mut other).await?;
    assert_eq!(templates, [(true, false)], "both allocations use the same template and the template itself refuses connections");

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
    assert_eq!(presence(&mut other, one_names).await?, (true, true, true, true));
    first.release(one.handle).await?;
    assert_eq!(presence(&mut other, one_names).await?, (false, false, false, false));
    assert!(!sqlx::query_scalar::<_, bool>(active).bind(pid).fetch_one(&mut other).await?);
    first.close().await?;

    assert_eq!(identity(&two_names.pool_url).await?.1, two_names.database);
    kill_process_group(Pid::from_raw(group).ok_or_else(|| io::Error::other("invalid session process group"))?, Signal::KILL).map_err(io::Error::from)?;
    assert_eq!(timeout(DEADLINE, second.child.wait()).await??.signal(), Some(Signal::KILL.as_raw()));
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

#[rstest]
#[case::typescript(Target::TypeScript)]
#[case::python(Target::Python)]
#[tokio::test]
async fn leaving_scope_releases_its_database_while_a_sibling_stays_connected(#[case] target: Target) -> Result<(), Box<dyn Error>> {
    const PYTHON: &str = r#"
from dataclasses import asdict
import json
import sys
from resources import fixtures
from zirbana.engine import Engine
from zirbana.testing import fixture

engine = Engine(executable=sys.argv[1])
with fixture(fixtures.db, engine=engine) as survivor:
    try:
        with fixture(fixtures.db, engine=engine) as scoped:
            print(json.dumps([asdict(scoped), asdict(survivor)]), flush=True)
            input()
            raise ArithmeticError
    except ArithmeticError:
        print(json.dumps("released"), flush=True)
        input()
"#;
    const TYPESCRIPT: &str = "
import { postgres } from 'zirbana';
import { fixture } from 'zirbana/testing';
import { mkdirSync, symlinkSync } from 'node:fs';
import { createInterface } from 'node:readline';

const engine = `node_modules/@zirbana/cli-${process.platform}-${process.arch}`;
mkdirSync(engine, { recursive: true });
symlinkSync(process.argv[2], `${engine}/zirbana`);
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
    let scope = home_identity(EngineHome::User(home.path()))?;
    let cleanup = Cleanup::labelled(&docker, Label::Home, scope.clone(), None);
    let project = tempfile::tempdir()?;
    let mut command = match target {
        Target::Python => {
            let app = json!({"id":"app:shop","source":{"python":{"folder":"./shop"}},"resources":{"db":{"postgres":{"extensions":["vector"]}}}});
            let reader = target.render(&serde_path_to_error::deserialize(app)?);
            fs_err::tokio::write(project.path().join("resources.py"), reader).await?;
            fs_err::tokio::write(project.path().join("fixture.py"), PYTHON).await?;
            let mut python = Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.venv/bin/python"));
            python.env("PYTHONPATH", concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/python/zirbana/python")).arg("fixture.py");
            python
        }
        Target::TypeScript => {
            fs_err::tokio::create_dir(project.path().join("node_modules")).await?;
            fs_err::tokio::symlink("../zirbana", project.path().join("node_modules/zirbana")).await?;
            fs_err::tokio::write(project.path().join("fixture.mjs"), TYPESCRIPT).await?;
            Command::new("cp").arg("-R").arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana")).arg(project.path()).status().await?.exit_ok()?;
            let mut node = Command::new("node");
            node.arg("fixture.mjs");
            node
        }
        _ => return Err("no fixture client for this language".into()),
    };
    let mut session = session(home.path()).await?;
    let mut test = command
        .arg(ENGINE)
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
    sqlx::query("BEGIN").execute(&mut scoped).await?;
    let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut scoped).await?;
    assert_eq!(sqlx::query_as::<_, (String, f64)>(vector).fetch_one(&mut scoped).await?, (given.database.clone(), 5.0));
    let exists = "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)";
    let active = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE pid = $1 AND datname = $2)";
    assert!(sqlx::query_scalar::<_, bool>(exists).bind(&given.database).fetch_one(&mut survivor).await?);
    assert!(sqlx::query_scalar::<_, bool>(active).bind(pid).bind(&given.database).fetch_one(&mut survivor).await?);
    console.input.write_all(b"\n").await?;
    assert_eq!(console.answer::<String>().await?, "released");
    assert!(!sqlx::query_scalar::<_, bool>(exists).bind(&given.database).fetch_one(&mut survivor).await?);
    assert!(!sqlx::query_scalar::<_, bool>(active).bind(pid).bind(&given.database).fetch_one(&mut survivor).await?);
    drop(scoped);
    assert_eq!(sqlx::query_as::<_, (String, f64)>(vector).fetch_one(&mut survivor).await?, (control.database, 5.0));
    survivor.close().await?;
    console.input.write_all(b"\n").await?;
    drop(console);
    timeout(DEADLINE, test.wait()).await??.exit_ok()?;
    timeout(DEADLINE, session.wait()).await??.exit_ok()?;
    Ok(cleanup.closed().await?)
}

#[tokio::test]
async fn a_shared_fixture_replaces_its_missing_pooler_while_the_database_stays_live() -> Result<(), Box<dyn Error>> {
    let home = home()?;
    let docker = local_docker().await?;
    let scope = home_identity(EngineHome::User(home.path()))?;
    let cleanup = Cleanup::labelled(&docker, Label::Home, scope.clone(), None);
    let mut session = session(home.path()).await?;
    let app = tempfile::tempdir()?;
    let (mut attached, label) = Attached::start(home.path(), app.path(), 0).await?;
    let request = json!({ "postgres": { "settings": { "statement_timeout": "249ms" } } });
    let first = attached.fixture(&request, "shared").await?;
    assert_eq!(identity(&first.values.pool_url).await?.2, "249ms");
    let mut previous = PgConnection::connect(&first.values.url).await?;
    sqlx::query("CREATE TABLE marker (value int)").execute(&mut previous).await?;
    sqlx::query("INSERT INTO marker VALUES (73)").execute(&mut previous).await?;
    let live = "SELECT pg_backend_pid(), oid::bigint, (SELECT value FROM marker) FROM pg_database WHERE datname = current_database()";
    let original = sqlx::query_as::<_, (i32, i64, i32)>(live).fetch_one(&mut previous).await?;
    let before = listed(&docker, &scope, label.as_ref()).await?;
    let suffix = format!("-{POOLER}");
    let (pooler, removed_id) = before.iter().find(|(name, _)| name.ends_with(&suffix)).ok_or_else(|| io::Error::other("no pooler to remove"))?;
    docker.api().remove_container(removed_id, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await?;
    let database = listed(&docker, &scope, label.as_ref()).await?;
    assert_eq!(database.len(), 1);
    assert_eq!(sqlx::query_as::<_, (i32, i64, i32)>(live).fetch_one(&mut previous).await?, original);

    let second = attached.fixture(&request, "shared").await?;
    let after = listed(&docker, &scope, label.as_ref()).await?;
    assert_eq!(before.keys().collect::<Vec<_>>(), after.keys().collect::<Vec<_>>());
    assert_eq!(after.len(), 2);
    assert!(database.iter().all(|(name, id)| after.get(name) == Some(id)));
    assert!(after.get(pooler).is_some_and(|id| id != removed_id));
    let expected = (second.values.user.clone(), second.values.database.clone(), "249ms".to_owned());
    assert_eq!(identity(&second.values.url).await?, expected);
    assert_eq!(identity(&second.values.pool_url).await?, expected);
    let mut peer = PgConnection::connect(&second.values.pool_url).await?;
    assert_eq!(sqlx::query_as::<_, (i32, i64, i32)>(live).fetch_one(&mut previous).await?, original);
    assert_eq!(original.2, 73);
    assert_eq!(first.values.port, second.values.port);
    assert!(sqlx::query_scalar::<_, bool>("SELECT to_regclass('marker') IS NULL").fetch_one(&mut peer).await?);
    previous.close().await?;
    peer.close().await?;
    attached.release(second.handle).await?;
    attached.release(first.handle).await?;
    attached.close().await?;
    removed(&docker, after.into_values().collect()).await?;
    timeout(DEADLINE, session.wait()).await??.exit_ok()?;
    Ok(cleanup.closed().await?)
}
