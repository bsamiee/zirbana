use core::error::Error;
use core::num::NonZero;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::os::unix::process::{CommandExt, parent_id};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use bollard::query_parameters::ListContainersOptions;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::time::{sleep, timeout};
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::docker::{Configuration, Container, Fixture, FixtureDatabase, Isolation};
use zirbana_postgres::{Endpoints, Server};
use zirbana_registry::PinnedImage;

use crate::support::endpoint::{docker_host, local_docker};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) docker: Docker,
    pub(crate) fixture: Fixture,
    pub(crate) password: SecretString,
    project: Project,
    databases: AtomicUsize,
}

impl Shared {
    pub(crate) async fn open() -> Result<Self, Box<dyn Error>> {
        let run = format!("databases-{}", std::env::var("NEXTEST_RUN_ID").unwrap_or_else(|_| parent_id().to_string()));
        let (docker, image, lock) = (local_docker().await?, ServiceEngine::Postgres.image(), PathBuf::from(format!("/tmp/{run}.lock")));
        let settings = BTreeMap::from([("max_connections".to_owned(), "600".to_owned())]);
        removed_after_run(&run, &lock)?;
        let image = PinnedImage::new(&image.reference, image.digest.clone(), None);
        docker.acquire(&image, None).await?;
        let declared = FixtureDatabase { name: "case", .. };
        let project = Project::new(NAMESPACE, run);
        let fixture = Fixture::lease(&docker, &project, &Configuration { image: &image, settings: &settings, .. }, &declared, Isolation::Shared { lock: &lock }).await?;
        let filters = Some([("name".to_owned(), vec![format!("^/?{NAMESPACE}\\.{project}\\..*\\.postgres$")])].into());
        let held = docker.api().list_containers(Some(ListContainersOptions { filters, ..ListContainersOptions::default() })).await?;
        let name = held.into_iter().find_map(|held| held.names?.pop()).ok_or("the shared server has no container")?;
        let environment = docker.container(name.trim_start_matches('/')).await?.and_then(|held| held.config?.env).unwrap_or_default();
        let password = environment.iter().find_map(|setting| setting.strip_prefix("POSTGRES_PASSWORD=")).ok_or("the shared server states no password")?;
        let scope = name.strip_suffix(".postgres").and_then(|name| name.strip_prefix(&format!("/{NAMESPACE}."))).ok_or("the shared server belongs to no project")?;
        Ok(Self { docker, project: Project::new(NAMESPACE, scope), password: password.into(), fixture, databases: AtomicUsize::new(0) })
    }

    pub(crate) fn server<'held>(&'held self, owner: &'held str) -> Server<'held> {
        let container = Container { docker: &self.docker, project: &self.project, name: "postgres" };
        let endpoints = Endpoints { server: self.fixture.ports.server, password: &self.password, container: Some(container), .. };
        Server { endpoints, owner, reserved_schemas: &["observed"], concurrency: const { NonZero::new(4).unwrap() }, .. }
    }

    pub(crate) fn name(&self, purpose: &str) -> String { format!("{}_{purpose}_{}", self.fixture.database, self.databases.fetch_add(1, Ordering::Relaxed)) }

    pub(crate) fn options(&self, database: &str) -> PgConnectOptions { options(self.fixture.ports.server, "postgres", &self.password, database) }

    pub(crate) fn pool(&self, database: &str) -> PgPool { PgPoolOptions::new().max_connections(8).connect_lazy_with(self.options(database)) }

    pub(crate) async fn administered(&self, statement: String) -> Result<(), sqlx::Error> {
        let mut administrator = PgConnection::connect_with(&self.options("postgres")).await?;
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut administrator).await?;
        administrator.close().await
    }

    pub(crate) async fn database(&self, purpose: &str) -> Result<PgPool, sqlx::Error> {
        let name = self.name(purpose);
        self.administered(format!("CREATE DATABASE \"{name}\"")).await?;
        Ok(self.pool(&name))
    }

    pub(crate) async fn close(mut self) -> Result<(), Box<dyn Error>> {
        let mut administrator = PgConnection::connect_with(&self.options("postgres")).await?;
        let dropping = "SELECT format('DROP DATABASE %I WITH (FORCE)', datname) FROM pg_database WHERE starts_with(datname, $1 || '_') OR starts_with(datname, 'recovering ' || $1)
                        UNION ALL SELECT format('DROP ROLE %I', rolname) FROM pg_roles WHERE starts_with(rolname, $1 || '_') AND rolname NOT IN ($1 || '_read', $1 || '_owner')";
        for statement in sqlx::query_scalar::<_, String>(dropping).bind(&self.fixture.database).fetch_all(&mut administrator).await? {
            sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut administrator).await?;
        }
        administrator.close().await?;
        Ok(self.fixture.release().await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn removed_after_run(run: &str, lock: &Path) -> Result<(), Box<dyn Error>> {
    const REMOVE: &str = r#"tail --pid="$1" --follow /dev/null
docker container ls --all --quiet --filter "name=$2" | xargs --no-run-if-empty docker container rm --force --volumes
docker network ls --quiet --filter "name=$2" | xargs --no-run-if-empty docker network rm
rm -f "$3" "$3.removal""#;
    match fs_err::File::create_new(lock.with_added_extension("removal")) {
        Err(held) if held.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        created => created.map(drop)?,
    }
    let mut remover = Command::new("sh");
    remover.args(["-c", REMOVE, "sh", &parent_id().to_string(), run]).arg(lock).env("DOCKER_HOST", docker_host()?).process_group(0);
    remover.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    Ok(())
}

pub(crate) fn options(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> PgConnectOptions {
    PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(port.get()).username(role).password(password.expose_secret()).database(database).ssl_mode(PgSslMode::Disable)
}

pub(crate) async fn login(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<PgConnection, sqlx::Error> {
    PgConnection::connect_with(&options(port, role, password, database)).await
}

pub(crate) fn sqlstate<T>(outcome: Result<T, sqlx::Error>) -> Result<Option<String>, sqlx::Error> {
    match outcome {
        Ok(_) => Ok(None),
        Err(sqlx::Error::Database(answer)) => Ok(answer.code().map(std::borrow::Cow::into_owned)),
        Err(other) => Err(other),
    }
}

pub(crate) async fn until(pool: &PgPool, condition: &str) -> Result<(), Box<dyn Error>> {
    let holding = async {
        while !sqlx::query_scalar::<_, bool>(AssertSqlSafe(format!("SELECT {condition}"))).fetch_one(pool).await? {
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, sqlx::Error>(())
    };
    Ok(timeout(Duration::from_secs(60), holding).await.map_err(|_elapsed| format!("still false: {condition}"))??)
}
