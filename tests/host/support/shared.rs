use core::error::Error;
use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::PathBuf;
use std::sync::nonpoison::Mutex;

use bollard::models::{ContainerCreateBody, ExecConfig};
use nonempty_collections::NonEmptyArrayExt;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Cmd, FromRedisValue, IntoConnectionInfo, RedisConnectionInfo, RedisResult, ToRedisArgs};
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::net::UnixStream;
use zirbana::app::process::Ready;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_deployment::development::sessions::Broker;
use zirbana_deployment::host::Engine;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::ports::endpoint;
use zirbana_docker::{ContainerSpec, Docker, Project};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_leases::{Client, LeaseKey};
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::tenants::{self, Tenancy, TenantChange, UserChange};
use zirbana_placement::catalog::{REGION, ServiceEngine};
use zirbana_postgres::docker::Container;
use zirbana_postgres::installation::PORT;
use zirbana_postgres::{Endpoints, Server};
use zirbana_registry::PinnedImage;
use zirbana_valkey::container::{self, ServerConfig, Storage};

use super::endpoint::local_docker;
use super::{ENGINE, unique};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PASSWORD: &str = "zirbana-trial";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Shared {
    pub(crate) port: NonZero<u16>,
    docker: Docker,
    project: Project,
}

impl Shared {
    pub(crate) async fn start(name: &str, image: PinnedImage, port: NonZero<u16>, body: ContainerCreateBody, check: Check, uploads: Vec<Upload>) -> Result<Self, Box<dyn Error>> {
        static HELD: Mutex<Vec<Client<UnixStream>>> = Mutex::new(Vec::new());
        let (docker, engine, key) = (local_docker().await?, Engine::read(ENGINE.into())?, LeaseKey::try_new(name)?);
        let folder = PathBuf::from(format!("/tmp/zirbana-host-{}", rustix::process::getuid().as_raw()));
        let broker = Broker::connect(&folder, &engine, &docker).await?;
        let held = broker.hold(&key).await?;
        let owner = broker.owner(name)?;
        let lock = folder.join(format!("{name}.{}.lock", owner.engine));
        let project = Project::new(NAMESPACE, format!("host-{name}-{}", owner.engine)).owned_by(owner);
        let service = ContainerSpec::service(&project, name, image, &[(port, None)], body);
        let spec = ContainerSpec { probe: Probe { check: Some(check), ..service.probe }, uploads, ..service };
        let starting = Lock::acquire_async(lock, Access::Exclusive).await?;
        let id = Box::pin(docker.converge(&spec)).await.map_err(|failures| format!("{failures:?}"))?;
        drop(starting);
        let port = docker
            .container(&id)
            .await?
            .and_then(|container| endpoint(&container, port, IpAddr::is_loopback))
            .and_then(|address| NonZero::new(address.port()))
            .ok_or_else(|| io::Error::other(format!("Docker published no loopback port for {port} of {}", spec.name)))?;
        HELD.lock().push(held);
        Ok(Self { port, docker, project })
    }

    pub(crate) fn login(&self, database: &str) -> PgConnectOptions {
        PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(self.port.get()).username("postgres").password(PASSWORD).database(database).ssl_mode(PgSslMode::Disable)
    }

    pub(crate) const fn server<'held>(&'held self, owner: &'held str, password: &'held SecretString) -> Server<'held> {
        let container = Container { docker: &self.docker, project: &self.project, name: "postgres" };
        let endpoints = Endpoints { server: self.port, password, container: Some(container), .. };
        Server { endpoints, owner, reserved_schemas: &["observed"], concurrency: const { NonZero::new(4).unwrap() }, .. }
    }

    pub(crate) async fn administered(&self, statement: impl Into<String>) -> Result<(), sqlx::Error> {
        let mut administrator = PgConnection::connect_with(&self.login("postgres")).await?;
        sqlx::raw_sql(AssertSqlSafe(statement.into())).execute(&mut administrator).await?;
        administrator.close().await
    }

    pub(crate) async fn created(&self, purpose: &str) -> Result<String, sqlx::Error> {
        let name = unique(purpose).replace('-', "_");
        self.administered(format!("CREATE DATABASE {name}")).await?;
        Ok(name)
    }

    pub(crate) fn connected(&self, database: &str) -> PgPool { PgPoolOptions::new().max_connections(8).connect_lazy_with(self.login(database)) }

    pub(crate) async fn pool(&self, purpose: &str) -> Result<PgPool, sqlx::Error> { self.created(purpose).await.map(|name| self.connected(&name)) }

    pub(crate) async fn output(&self, database: &str, command: &[&str]) -> Result<String, Box<dyn Error>> {
        let environment = [("PGUSER", "postgres"), ("PGPASSWORD", PASSWORD), ("PGDATABASE", database)].map(|(name, value)| format!("{name}={value}"));
        let program = ExecConfig { cmd: Some(command.iter().map(|&word| word.to_owned()).collect()), env: Some(environment.into()), ..ExecConfig::default() };
        Ok(String::from_utf8(self.docker.output(&self.project.container_name("postgres"), program).await?)?)
    }

    pub(crate) async fn dump(&self, database: &str, schema: &str) -> Result<String, Box<dyn Error>> {
        self.output(database, &["pg_dump", "--schema-only", "--restrict-key=tests", "--schema", schema]).await
    }

    pub(crate) async fn log(&self) -> Result<String, Box<dyn Error>> { Ok(self.docker.tail_logs(&self.project.container_name("postgres"), 100_000, Limits { bytes: 1 << 26, .. }).await?) }

    pub(crate) async fn dropped(&self, pool: &PgPool) -> Result<(), sqlx::Error> {
        self.administered(format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", pool.connect_options().get_database().unwrap_or_default())).await
    }

    pub(crate) async fn with_database<T, E: From<sqlx::Error>>(&self, purpose: &str, run: impl AsyncFnOnce(&str) -> Result<T, E>) -> Result<T, E> {
        let name = self.created(purpose).await?;
        let outcome = run(&name).await;
        let cleanup = self.administered(format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await;
        let value = outcome?;
        cleanup?;
        Ok(value)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn postgres() -> Result<Shared, Box<dyn Error>> {
    let image = ServiceEngine::Postgres.image();
    let body = ContainerCreateBody {
        cmd: Some(["postgres", "-c", "listen_addresses=*", "-c", "max_connections=1000", "-c", "fsync=off"].map(str::to_owned).into()),
        env: Some(vec![format!("POSTGRES_PASSWORD={PASSWORD}")]),
        ..ContainerCreateBody::default()
    };
    let ready = ["pg_isready", "--host=127.0.0.1", "--username=postgres"].map(str::to_owned).into_nonempty_vec();
    Shared::start("postgres", PinnedImage::new(&image.reference, image.digest.clone(), None), PORT, body, Check::Command(ready), Vec::new()).await
}

pub(crate) async fn archive_store(bucket: &str, lock: bool) -> Result<(ObjectStorage, String, [[(&'static str, &'static str); 2]; 2]), Box<dyn Error>> {
    let [administrator, writer, deletion] = [("admin", "admin-trial"), ("writer", "write-trial"), ("deletion", "remove-trial")].map(|(id, secret)| AccessKey { id, secret, session_token: None });
    let endpoint = zirbana_docker_tests::store(zirbana_docker_tests::Store::Seaweedfs, administrator.id, administrator.secret)?;
    let server = tenants::Server::connect(tenants::Engine::Seaweedfs, &endpoint, REGION, administrator, Duration::from_secs(30));
    server.storage().s3().create_bucket().bucket(bucket).object_lock_enabled_for_bucket(lock).send().await?;
    let resource = format!("arn:aws:s3:::{bucket}");
    let shared = ["s3:ListBucket", "s3:ListBucketVersions", "s3:GetObject", "s3:GetObjectVersion", "s3:GetObjectRetention", "s3:GetObjectLegalHold"];
    let prune = ["s3:PutObject", "s3:DeleteObject", "s3:DeleteObjectVersion", "s3:ListBucketMultipartUploads", "s3:ListMultipartUploadParts", "s3:AbortMultipartUpload"];
    let changes = [(writer, &["s3:PutObject"][..]), (deletion, prune.as_slice())]
        .into_iter()
        .map(|(key, access)| {
            let policy = json!({ "Version": "2012-10-17", "Statement": [{
            "Effect": "Allow", "Action": shared.iter().chain(access).collect::<Vec<_>>(), "Resource": [resource, format!("{resource}/*")]
        }] });
            (Tenancy { user: key.id, bucket }, [UserChange::Create, UserChange::PutPolicy(policy), UserChange::CreateKey(key)].map(TenantChange::ChangeUser).into())
        })
        .collect();
    server.apply(&changes, NonZero::<usize>::MIN).await.into_values().try_for_each(|(_, error)| Err(error))?;
    let writing = [("S3_ACCESS_KEY_ID", writer.id), ("S3_SECRET_ACCESS_KEY", writer.secret)];
    let removing = [("ARCHIVE_DELETE_S3_ACCESS_KEY_ID", deletion.id), ("ARCHIVE_DELETE_S3_SECRET_ACCESS_KEY", deletion.secret)];
    Ok((server.storage().clone(), endpoint, [writing, removing]))
}

pub(crate) async fn login(port: NonZero<u16>, user: &str, password: &SecretString) -> RedisResult<MultiplexedConnection> {
    let credentials = RedisConnectionInfo::default().set_username(user).set_password(password.expose_secret());
    let address = ("127.0.0.1", port.get()).into_connection_info()?.set_redis_settings(credentials);
    let timeout = Some(Ready::within().into());
    redis::Client::open(address)?.get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_connection_timeout(timeout).set_response_timeout(timeout)).await
}

pub(crate) async fn call<T: FromRedisValue>(session: &MultiplexedConnection, words: impl ToRedisArgs) -> RedisResult<T> { Cmd::new().arg(words).query_async(&mut session.clone()).await }

pub(crate) fn cache_image(engine: container::Engine) -> PinnedImage {
    let image = match engine {
        container::Engine::Valkey => ServiceEngine::Valkey,
        container::Engine::Redis => ServiceEngine::Redis,
    }
    .image();
    PinnedImage::new(&image.reference, image.digest.clone(), None)
}

pub(crate) async fn cache(engine: container::Engine) -> Result<Shared, Box<dyn Error>> {
    let config = ServerConfig { engine, storage: Storage::Cache, max_memory: None, administrator: &SecretString::from(PASSWORD) };
    let environment = vec![format!("{}={PASSWORD}", container::Engine::PASSWORD_VARIABLE)];
    let body = ContainerCreateBody { cmd: Some(config.command([]).into()), env: Some(environment), ..ContainerCreateBody::default() };
    Shared::start(&engine.to_string(), cache_image(engine), zirbana_valkey::PORT, body, Check::Command(engine.ready()), vec![config.users()]).await
}
