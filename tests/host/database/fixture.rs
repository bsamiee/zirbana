use core::error::Error;
use core::time::Duration;
use std::collections::HashMap;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;

use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, RemoveContainerOptions};
use itertools::Itertools;
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;
use zirbana::app::App;
use zirbana_configuration::Target;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::{Docker, Label};
use zirbana_postgres::pgbouncer;

use super::server::sqlstate;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::{ENGINE, home, own_home, session};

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
        let mut child = command.process_group(group).stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
        let (input, output) = child.stdin.take().zip(child.stdout.take()).ok_or_else(|| io::Error::other(format!("{file} opened no streams")))?;
        Ok(Self { child, input, output: BufReader::new(output).lines() })
    }

    async fn answer<T: DeserializeOwned>(&mut self) -> Result<T, Box<dyn Error>> {
        let line = self.output.next_line().await?.ok_or("a borrower ended before it answered")?;
        Ok(zirbana::decoding::read(line.as_bytes())?)
    }

    async fn leave(&mut self) -> io::Result<()> { self.input.write_all(b"\n").await }
}

async fn standing(docker: &Docker, home: &str) -> Result<Vec<String>, bollard::errors::Error> {
    let filters = Some(HashMap::from([("label".to_owned(), vec![format!("{}={home}", NAMESPACE.key(Label::Home))]), ("name".to_owned(), vec!["fixture".to_owned()])]));
    let containers = docker.api().list_containers(Some(ListContainersOptions { all: true, filters: filters.clone(), ..ListContainersOptions::default() })).await?;
    let networks = docker.api().list_networks(Some(ListNetworksOptions { filters })).await?;
    Ok(containers.into_iter().filter_map(|held| held.names?.into_iter().next()).chain(networks.into_iter().filter_map(|held| held.name)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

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

    let pooler = remaining.iter().find(|name| name.ends_with(&format!("-{}", pgbouncer::NAME))).ok_or("the shared server has no pooler")?;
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
