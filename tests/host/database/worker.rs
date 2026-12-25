use core::num::{NonZero, ParseIntError};
use core::time::Duration;
use std::io;

use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use nonempty_collections::NonEmptyArrayExt;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use tokio::time;
use tokio::time::error::Elapsed;
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, DockerError, Project};
use zirbana_docker_tests::Object;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{JobsError, Lease, ScheduleError};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::postgres::PORT;
use zirbana_registry::PinnedImage;

use super::queue::{local, remote};
use crate::support::endpoint::local_docker;
use crate::support::{own, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(super) enum Failed {
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Refusal(#[from] InvalidValue),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Worker(#[from] JobsError),
    #[error(transparent)]
    Postgres(#[from] zirbana_postgres::PostgresError),
    #[error(transparent)]
    Schedule(#[from] ScheduleError),
    #[error(transparent)]
    Case(#[from] zirbana_jobs_tests::Failed),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Port(#[from] ParseIntError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Deadline(#[from] Elapsed),
}

pub(super) const PASSWORD: &str = "zirbana-trial";

pub(super) struct Served {
    pub(super) container: String,
    pub(super) port: u16,
}

impl Served {
    async fn pool(&self, user: &str, database: &str) -> Result<PgPool, sqlx::Error> {
        let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(self.port).username(user).password(PASSWORD).database(database).ssl_mode(PgSslMode::Disable);
        PgPoolOptions::new().max_connections(4).connect_with(options).await
    }

    async fn database(&self, database: &str) -> Result<PgPool, JobsError> {
        let admin = self.pool("postgres", "postgres").await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}"))).execute(&admin).await?;
        admin.close().await;
        let (pool, schema) = (self.pool("postgres", database).await?, Schema::default());
        schema.install(&mut *pool.acquire().await?).await?;
        for queue in [local("uploads"), remote("transcoded")] {
            schema.define(&pool, &queue).await?;
        }
        Ok(pool)
    }
}

pub(super) async fn on<T>(case: &str, run: impl AsyncFnOnce(&Served) -> Result<T, Failed>) -> Result<T, Failed> {
    let docker = local_docker().await?;
    let image = ServiceEngine::Postgres.image();
    let image = PinnedImage::new(&image.reference, image.digest.clone(), None);
    let name = unique(&format!("host-pg-{case}"));
    own(&docker, &[Object::Named(&name)])?;
    Box::pin(docker.acquire(&image, None)).await?;
    let binding = format!("{PORT}/tcp");
    let published = [(binding.clone(), Some(vec![PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(String::new()) }]))].into();
    let project = Project::new(NAMESPACE, name.clone());
    let body = ContainerCreateBody {
        cmd: Some(["postgres", "-c", "listen_addresses=*"].map(str::to_owned).into()),
        env: Some(vec![format!("POSTGRES_PASSWORD={PASSWORD}")]),
        host_config: Some(HostConfig { port_bindings: Some(published), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let command = ["pg_isready", "--host=127.0.0.1", "--username=postgres"].map(str::to_owned).into_nonempty_vec();
    let probe = Probe { check: Some(Check::Command(command)), within: Duration::from_mins(1) };
    let spec = Box::new(ContainerSpec { project: project.clone(), name: name.clone(), identity: format!("instance:{name}"), image: image.clone(), body, probe, .. });
    docker.converge(&spec).await.map_err(|failures| io::Error::other(format!("{failures:?}")))?;
    let inspected = docker.api().inspect_container(&name, None).await?;
    let port = inspected
        .network_settings
        .and_then(|settings| settings.ports)
        .and_then(|mut ports| ports.remove(&binding).flatten())
        .and_then(|bindings| bindings.into_iter().find_map(|bound| bound.host_port))
        .ok_or_else(|| io::Error::other(format!("Docker published no port for {binding}")))?
        .parse()?;
    let server = Served { container: name, port };
    time::timeout(Duration::from_secs(120), run(&server)).await?
}

pub(super) async fn leased(pool: &PgPool, queue: &str, lease: &str) -> Result<(String, String), sqlx::Error> {
    let (id, delivery) = sqlx::query_as::<_, (Uuid, Uuid)>("SELECT id, delivery FROM jobs.lease($1, ARRAY[uuidv7()], 5, $2::interval, NULL)").bind(queue).bind(lease).fetch_one(pool).await?;
    Ok((id.to_string(), delivery.to_string()))
}

pub(super) fn lease(id: &str, delivery: &str) -> Lease { Lease { id: id.to_owned(), delivery: delivery.to_owned(), attempt: NonZero::<u32>::MIN } }

pub(super) async fn relay(source: &PgPool, target: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    let receipts = accepted(source, target).await?;
    sqlx::query("SELECT jobs.acknowledge($1::json)").bind(&receipts).execute(source).await?;
    sqlx::query_scalar("SELECT value->>'outcome' FROM json_array_elements($1::json)").bind(receipts).fetch_all(source).await
}

async fn accepted(source: &PgPool, target: &PgPool) -> Result<String, sqlx::Error> {
    let queues = sqlx::query_scalar::<_, String>("SELECT jobs.local_queues()::text").fetch_one(target).await?;
    let batch = sqlx::query_scalar::<_, String>("SELECT jobs.read_outbox($1::json)::text").bind(queues).fetch_one(source).await?;
    sqlx::query_scalar("SELECT jobs.accept_messages($1::json)::text").bind(batch).fetch_one(target).await
}

pub(super) async fn stored<T>(server: &Served, case: &str, run: impl AsyncFnOnce(&PgPool) -> Result<T, Failed>) -> Result<T, Failed> {
    let database = format!("case_{}", case.replace('-', "_"));
    let pool = server.database(&database).await?;
    let output = run(&pool).await;
    pool.close().await;
    output
}
