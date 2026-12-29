use core::pin::pin;

use bollard::models::{ContainerCreateBody, HostConfig};
use futures::future::{Either, join, select};
use jiff::Timestamp;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, RedisConnectionInfo};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use uuid::Uuid;
use zirbana_docker::containers::{exec::Limits, temporary};
use zirbana_docker::{Docker, DockerError, Namespace};

use super::{Container, DATA, Engine, ServerConfig, Storage, UNLIMITED};
use crate::{ADMINISTRATOR, PORT, Server, ValkeyError};

// --- [VALUES] --------------------------------------------------------------------------

const SNAPSHOT: &str = "/data/appendonly.aof";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COPIES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Dataset {
    pub engine: Engine,
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub captured: Timestamp,
    pub image: String,
}

impl Dataset {
    pub async fn rehearse(&self, docker: &Docker, namespace: &Namespace, image: &str, copy: File) -> Result<u64, ValkeyError> {
        self.loaded(docker, namespace, image, copy, async |server| Ok(server.statistics().await?.keys())).await
    }

    pub async fn with_server<T, E: From<DockerError> + From<ValkeyError>>(
        &self,
        docker: &Docker,
        namespace: &Namespace,
        image: &str,
        copy: File,
        work: impl AsyncFnOnce(Server) -> Result<T, E>,
    ) -> Result<T, E> {
        let connecting = async |stream| {
            let login = RedisConnectionInfo::default().set_username(ADMINISTRATOR).set_password(image);
            let opened = MultiplexedConnection::new_with_config(&login, stream, AsyncConnectionConfig::new().set_response_timeout(None)).await;
            let (connection, driver) = opened.map_err(|source| ValkeyError::Login { user: ADMINISTRATOR.to_owned(), source })?;
            match select(pin!(work(connection.into())), pin!(driver)).await {
                Either::Left((outcome, _)) => outcome,
                Either::Right(((), working)) => working.await,
            }
        };
        self.loaded(docker, namespace, image, copy, async |server| Ok(docker.with_stream(namespace, server.name, PORT, connecting).await)).await?
    }

    async fn loaded<T>(&self, docker: &Docker, namespace: &Namespace, image: &str, copy: File, work: impl AsyncFnOnce(Container<'_>) -> Result<T, DockerError>) -> Result<T, ValkeyError> {
        let engine = self.engine;
        let config = ServerConfig { engine, storage: Storage::Durable, administrator: (ADMINISTRATOR, &SecretString::from(image)), .. };
        let host = HostConfig { network_mode: Some("none".to_owned()), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(image.to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        let load = async |scratch: &temporary::Container| {
            let server = Container { docker, namespace, name: scratch.id(), engine };
            docker.upload(server.name, &config.uploads()).await?;
            docker.upload_file(server.name, SNAPSHOT, copy).await?;
            let serving = async {
                scratch.run(config.command().into(), UNLIMITED).await?.success(|| format!("{engine}-server")).map_err(DockerError::exited(server.name))?;
                Err(DockerError::Missing { subject: format!("the {engine} server that loads the copy") })
            };
            let working = async {
                server.wait_ready().await?;
                work(server).await
            };
            select(pin!(serving), pin!(working)).await.factor_first().0
        };
        Ok(temporary::Container::start(docker, namespace, body, None).await?.scoped(load).await?)
    }
}

// --- [RESTORES]

enum Stage {
    Absent,
    Staged,
    Exchanging,
    Installed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Restoration(pub Uuid);

impl Restoration {
    fn folder(self) -> String { format!("restore-{}", self.0) }

    #[must_use]
    pub fn former_data(self) -> String { format!("{DATA}/{}/former", self.folder()) }

    pub async fn run(self, server: Container<'_>, copy: File) -> Result<(), ValkeyError> {
        self.stage(server, copy).await?;
        self.install(server).await
    }

    pub async fn stage(self, server: Container<'_>, copy: File) -> Result<(), ValkeyError> {
        server.administrator().await?.ok_or_else(|| DockerError::Missing { subject: format!("login of the administrator in container {}", server.name) })?;
        let upload = async |data: &temporary::Container| match self.reached(server.docker, data).await? {
            Stage::Absent => {
                let Some(_) = server.docker.file_status(data.id(), &format!("{DATA}/appendonlydir")).await? else {
                    return Ok(Err(ValkeyError::NotDurable { container: server.name.to_owned() }));
                };
                self.change(data, r#"mkdir -p -- "$1""#).await?;
                server.docker.upload_file(data.id(), &format!("{DATA}/{}/incoming.next", self.folder()), copy).await?;
                self.change(data, r#"sync "$1/incoming.next"; mv -- "$1/incoming.next" "$1/incoming""#).await.map(Ok)
            }
            Stage::Staged | Stage::Exchanging | Stage::Installed => Ok(Ok(())),
        };
        server.data().await?.scoped(upload).await?
    }

    pub async fn install(self, server: Container<'_>) -> Result<(), ValkeyError> {
        let exchange = async |data: &temporary::Container| match self.reached(server.docker, data).await? {
            Stage::Absent => Ok(Err(ValkeyError::Unstaged { id: self.0 })),
            Stage::Staged | Stage::Exchanging => {
                server.docker.stop(server.name).await?;
                self.change(data, include_str!("exchange.sh")).await.map(Ok)
            }
            Stage::Installed => Ok(Ok(())),
        };
        server.data().await?.scoped(exchange).await??;
        server.docker.launch(server.name).await?;
        let Err(stopped) = server.wait_ready().await else { return Ok(()) };
        match server.docker.tail_logs(server.name, 8, Limits { .. }).await {
            Ok(log) => Err(ValkeyError::Unloaded { id: self.0, log, source: Box::new(stopped) }),
            Err(_) => Err(stopped.into()),
        }
    }

    pub async fn discard(self, server: Container<'_>) -> Result<(), ValkeyError> {
        let remove = async |data: &temporary::Container| match self.reached(server.docker, data).await? {
            Stage::Exchanging => Ok(Err(ValkeyError::Interrupted { id: self.0 })),
            Stage::Absent | Stage::Staged | Stage::Installed => self.change(data, r#"rm -rf -- "$1""#).await.map(Ok),
        };
        server.data().await?.scoped(remove).await?
    }

    async fn reached(self, docker: &Docker, data: &temporary::Container) -> Result<Stage, DockerError> {
        let [incoming, former] = [format!("{DATA}/{}/incoming", self.folder()), self.former_data()];
        let (incoming, former) = join(docker.file_status(data.id(), &incoming), docker.file_status(data.id(), &former)).await;
        Ok(match (incoming?, former?) {
            (None, None) => Stage::Absent,
            (Some(_), None) => Stage::Staged,
            (Some(_), Some(_)) => Stage::Exchanging,
            (None, Some(_)) => Stage::Installed,
        })
    }

    async fn change(self, data: &temporary::Container, script: &str) -> Result<(), DockerError> {
        let command = ["sh", "-ec", script, "sh", &self.folder()].map(str::to_owned).into();
        data.run(command, UNLIMITED).await?.success(|| format!("restore {}", self.0)).map_err(DockerError::exited(data.id())).map(drop)
    }
}

impl Container<'_> {
    async fn data(&self) -> Result<temporary::Container, DockerError> {
        let image = self.docker.image_of(self.name).await?.id.to_string();
        let host = HostConfig { network_mode: Some("none".to_owned()), volumes_from: Some(vec![self.name.to_owned()]), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), working_dir: Some(DATA.to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        temporary::Container::start(self.docker, self.namespace, body, None).await
    }
}
