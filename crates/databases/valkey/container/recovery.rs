use core::{num::NonZero, pin::pin};
use std::collections::BTreeSet;

use bollard::models::{ContainerCreateBody, HostConfig};
use futures::future::select;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use uuid::Uuid;
use zirbana_docker::containers::{self, exec::Limits, temporary};
use zirbana_docker::{DockerError, ProjectClient};
use zirbana_terminal::process::{CommandError, ExitStatus};

use super::{Container, DATA, NO_EVICTION, ServerConfig, Storage, UNLIMITED, USERS};
use crate::{ADMINISTRATOR, Engine, Login, PORT, Server, ServerSample, ValkeyError};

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
    pub async fn rehearse(&self, docker: &ProjectClient, image: &str, copy: File) -> Result<u64, ValkeyError> { Ok(self.sample(docker, image, HostConfig::default(), copy).await?.keys()) }

    async fn sample(&self, docker: &ProjectClient, image: &str, limits: HostConfig, copy: File) -> Result<ServerSample, ValkeyError> {
        self.loaded(docker, (image, &SecretString::from(image)), limits, copy, async |server| server.statistics().await).await
    }

    pub async fn with_server<T, E: From<DockerError> + From<ValkeyError>>(&self, docker: &ProjectClient, image: &str, copy: File, work: impl AsyncFnOnce(Server) -> Result<T, E>) -> Result<T, E> {
        let password = SecretString::from(image);
        let connecting = async |stream| work(Server::over(stream, Login { user: ADMINISTRATOR, password: &password }, None).await?).await;
        self.loaded(docker, (image, &password), HostConfig::default(), copy, async |server| Ok(docker.with_stream(server.name, PORT, connecting).await)).await?
    }

    async fn loaded<T>(
        &self,
        docker: &ProjectClient,
        (image, password): (&str, &SecretString),
        limits: HostConfig,
        copy: File,
        work: impl AsyncFnOnce(Container<'_>) -> Result<T, DockerError>,
    ) -> Result<T, ValkeyError> {
        let engine = self.engine;
        let config = ServerConfig { engine, storage: Storage::Durable { volume: None }, administrator: Login { user: ADMINISTRATOR, password }, .. };
        let command = config.command()?;
        let host = HostConfig { network_mode: Some("none".to_owned()), ..limits };
        let body = ContainerCreateBody { image: Some(image.to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        let load = async |scratch: &temporary::Container| {
            let server = Container { docker, name: scratch.id(), engine };
            docker.upload(server.name, &config.uploads()).await?;
            docker.upload_file(server.name, &format!("{DATA}/{}", config.snapshot()), copy).await?;
            let serving = async {
                scratch.run(command.into(), UNLIMITED).await?.success(format_args!("{engine}-server")).map_err(DockerError::exited(server.name))?;
                Err(DockerError::missing(format!("the {engine} server that loads the copy")))
            };
            let working = async {
                server.wait_ready().await?;
                work(server).await
            };
            select(pin!(serving), pin!(working)).await.factor_first().0
        };
        Ok(temporary::Container::start(docker, body, None).await?.scoped(load).await?)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Rehearsal {
    pub keys: u64,
    pub used_memory: u64,
    pub capacity: Capacity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Capacity {
    #[display("takes writes")]
    Sufficient,
    #[display("refuses writes that need memory, as its keys exceed the limit of {limit} bytes")]
    Exhausted { limit: NonZero<u64> },
    #[display("drops keys until the others fit the limit of {limit} bytes")]
    Evicting { limit: NonZero<u64> },
}

// --- [RESTORES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Stage {
    #[display("has no copy on the server")]
    Absent,
    #[display("has a copy on the server and replaced nothing yet")]
    Staged,
    #[display("replaces the data when the server starts")]
    Requested,
    #[display("replaced the data, and the server has not answered with the copy yet")]
    Exchanged,
    #[display("replaced the data of the server")]
    Installed,
    #[display("replaced the data of the server, and the former data is deleted")]
    Gone,
    #[display("returns the former data when the server starts")]
    Withdrawn,
}

impl Stage {
    const fn is_open(self) -> bool {
        match self {
            Self::Requested | Self::Exchanged | Self::Withdrawn => true,
            Self::Absent | Self::Staged | Self::Installed | Self::Gone => false,
        }
    }

    pub(crate) const fn remedy(self) -> &'static str {
        match self {
            Self::Absent => "Stage its copy first",
            Self::Staged | Self::Requested | Self::Exchanged => "Install the copy, or undo the restore",
            Self::Installed | Self::Gone => "To replace that data, restore a copy under a new ID",
            Self::Withdrawn => "Undo the restore again, which starts the server",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restoration {
    pub id: Uuid,
}

impl Restoration {
    fn folder(self) -> String { format!("{DATA}/restore-{}", self.id) }

    pub fn former(self) -> String { format!("{}/former", self.folder()) }

    fn loading(self) -> String { format!("{DATA}/loading-{}", self.id) }

    pub async fn admit(self, server: Container<'_>) -> Result<Stage, ValkeyError> { self.advance(server, async |_, stage| Ok(stage)).await }

    pub async fn stage(self, server: Container<'_>, copy: File) -> Result<(), ValkeyError> {
        let staging = async |data: &temporary::Container, stage| match stage {
            Stage::Absent => {
                self.change(data, r#"rm -rf -- "$1.next"; mkdir -- "$1.next""#).await?;
                server.docker.upload_file(data.id(), &format!("{}.next/incoming", self.folder()), copy).await?;
                self.change(data, r#"sync "$1.next/incoming" "$1.next"; mv -- "$1.next" "$1"; sync ."#).await
            }
            Stage::Staged | Stage::Requested | Stage::Exchanged | Stage::Installed | Stage::Gone => Ok(()),
            Stage::Withdrawn => Err(self.refused(stage)),
        };
        self.advance(server, staging).await
    }

    pub async fn install(self, server: Container<'_>) -> Result<(), ValkeyError> {
        let installing = async |data: &temporary::Container, stage| {
            match stage {
                Stage::Absent | Stage::Withdrawn => return Err(self.refused(stage)),
                Stage::Staged | Stage::Requested => {
                    server.docker.stop(server.name).await?;
                    self.change(data, r#"mkdir -p -- "$1/former""#).await?;
                    server.docker.restart(server.name).await?;
                }
                Stage::Exchanged | Stage::Installed | Stage::Gone => _ = server.docker.launch(server.name).await?,
            }
            match server.wait_ready().await {
                Err(ended) if has_ended(&ended) => {
                    let log = server.docker.tail_logs(server.name, 8, Limits { .. }).await?;
                    Err(ValkeyError::Unloaded { id: self.id, log, source: Box::new(ended) })
                }
                ready => {
                    ready?;
                    self.change(data, r#"rm -f -- "$2"; sync ."#).await
                }
            }
        };
        self.advance(server, installing).await
    }

    pub async fn undo(self, server: Container<'_>) -> Result<(), ValkeyError> {
        let undoing = async |data: &temporary::Container, stage| {
            let ready = match stage {
                Stage::Absent => Ok(()),
                Stage::Staged => {
                    server.docker.launch(server.name).await?;
                    server.wait_ready().await
                }
                Stage::Requested | Stage::Exchanged | Stage::Withdrawn => {
                    server.docker.stop(server.name).await?;
                    self.change(data, r#"[ ! -d "$1" ] || : > "$1/undo""#).await?;
                    server.docker.restart(server.name).await?;
                    server.wait_ready().await
                }
                Stage::Installed | Stage::Gone => return Err(self.refused(stage)),
            };
            match (Restorations::read(data).await?.stage(self), ready) {
                (Stage::Absent | Stage::Staged, Err(unanswered)) if !has_ended(&unanswered) => Err(unanswered.into()),
                (Stage::Absent | Stage::Staged, Ok(()) | Err(_)) => self.change(data, r#"rm -rf -- "$1.next"; [ ! -d "$1" ] || mv -- "$1" "$1.next"; rm -rf -- "$1.next""#).await,
                (current, ready) => ready.map_err(ValkeyError::from).and_then(|()| Err(self.refused(current))),
            }
        };
        self.advance(server, undoing).await
    }

    pub async fn forget(self, server: Container<'_>) -> Result<(), ValkeyError> {
        let forgetting = async |data: &temporary::Container, stage| match stage {
            Stage::Absent | Stage::Staged | Stage::Requested | Stage::Exchanged | Stage::Withdrawn => Err(self.refused(stage)),
            Stage::Installed => match Restorations::read(data).await?.open() {
                Some((other, stage)) => Err(other.refused(stage)),
                None => self.change(data, r#"rm -rf -- "$1/former""#).await,
            },
            Stage::Gone => Ok(()),
        };
        self.advance(server, forgetting).await
    }

    const fn refused(self, stage: Stage) -> ValkeyError { ValkeyError::Restore { id: self.id, stage } }

    async fn advance<T>(self, server: Container<'_>, work: impl AsyncFnOnce(&temporary::Container, Stage) -> Result<T, ValkeyError>) -> Result<T, ValkeyError> {
        server.require_durable().await?;
        let working = async |data: &temporary::Container| {
            let stage = Restorations::read(data).await?.stage(self);
            match work(data, stage).await {
                Err(ValkeyError::Docker(failure)) => Err(*failure),
                outcome => Ok(outcome),
            }
        };
        server.data().await?.scoped(working).await?
    }

    async fn change(self, data: &temporary::Container, script: &str) -> Result<(), ValkeyError> {
        let command = ["sh", "-ec", script, "sh", &self.folder(), &self.loading()].map(str::to_owned).into();
        Ok(data.run(command, UNLIMITED).await?.success(format_args!("restore {}", self.id)).map_err(DockerError::exited(data.id())).map(drop)?)
    }
}

struct Restorations(BTreeSet<String>);

impl Restorations {
    async fn read(data: &temporary::Container) -> Result<Self, DockerError> {
        let script = format!(r"printf '%s\n' {DATA}/restore-* {DATA}/restore-*/* {DATA}/loading-*");
        let listed = data.run(["sh", "-c", &script].map(str::to_owned).into(), UNLIMITED).await?.success(script).map_err(DockerError::exited(data.id()))?;
        Ok(Self(String::from_utf8_lossy(&listed).lines().map(str::to_owned).collect()))
    }

    fn stage(&self, restoration: Restoration) -> Stage {
        let folder = restoration.folder();
        let within = |name: &str| self.0.contains(&format!("{folder}/{name}"));
        match (self.0.contains(&folder), within("undo"), within("incoming"), within("former"), self.0.contains(&restoration.loading())) {
            (false, ..) => Stage::Absent,
            (true, true, ..) => Stage::Withdrawn,
            (true, false, true, false, _) => Stage::Staged,
            (true, false, true, true, _) => Stage::Requested,
            (true, false, false, true, true) => Stage::Exchanged,
            (true, false, false, true, false) => Stage::Installed,
            (true, false, false, false, _) => Stage::Gone,
        }
    }

    fn open(&self) -> Option<(Restoration, Stage)> {
        let ids = self.0.iter().filter_map(|path| path.strip_prefix(DATA)?.strip_prefix("/restore-")?.parse().ok());
        ids.map(|id| (Restoration { id }, self.stage(Restoration { id }))).find(|(_, stage)| stage.is_open())
    }
}

impl Container<'_> {
    pub async fn rehearse(&self, dataset: &Dataset, copy: File) -> Result<Rehearsal, ValkeyError> {
        const KILLED: ExitStatus = ExitStatus::Exited(137);
        let (image, containers::Container { inspection, .. }) = (self.docker.image_of(self.name).await?.id, self.current().await?);
        let command = inspection.config.and_then(|config| config.cmd).unwrap_or_default();
        let option = |name: &str| command.array_windows().find_map(|[option, value]| (option.strip_prefix("--")? == name).then_some(value.as_str()));
        let HostConfig { memory, memory_swap, .. } = inspection.host_config.unwrap_or_default();
        let limits = HostConfig { memory, memory_swap, ..HostConfig::default() };
        let loaded = dataset.sample(self.docker, image.as_ref(), limits, copy).await;
        let sample = loaded.map_err(|failure| match (failure, memory) {
            (ValkeyError::Docker(ended), Some(limit @ 1..)) if matches!(*ended, DockerError::Exited { source: CommandError { status: KILLED, .. }, .. }) =>
                ValkeyError::Memory { container: self.name.to_owned(), limit: limit.cast_unsigned(), source: ended },
            (failure, _) => failure,
        })?;
        let used_memory = sample.used_memory().ok_or_else(|| DockerError::missing("memory use of the server that loaded the copy"))?;
        let exceeded = option("maxmemory").and_then(|bytes| bytes.parse::<NonZero<u64>>().ok()).filter(|limit| used_memory > limit.get());
        let capacity = match (exceeded, option("maxmemory-policy")) {
            (None, _) => Capacity::Sufficient,
            (Some(limit), None | Some(NO_EVICTION)) => Capacity::Exhausted { limit },
            (Some(limit), Some(_)) => Capacity::Evicting { limit },
        };
        Ok(Rehearsal { keys: sample.keys(), used_memory, capacity })
    }

    async fn current(&self) -> Result<containers::Container, DockerError> { self.docker.container(self.name).await?.ok_or_else(|| DockerError::missing(format!("container {}", self.name))) }

    async fn require_durable(&self) -> Result<(), ValkeyError> {
        let container = self.current().await?;
        let command = container.inspection.config.as_ref().and_then(|config| config.cmd.as_deref()).unwrap_or_default();
        let contains = |words: [&str; 2]| command.array_windows().any(|pair: &[String; 2]| *pair == words);
        (contains([DATA, USERS]) && contains(["--appendonly", "yes"])).ok_or_else(|| ValkeyError::NotDurable { container: self.name.to_owned() })
    }

    async fn data(&self) -> Result<temporary::Container, DockerError> {
        let image = self.docker.image_of(self.name).await?.id.to_string();
        let host = HostConfig { network_mode: Some("none".to_owned()), volumes_from: Some(vec![self.name.to_owned()]), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), working_dir: Some(DATA.to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        temporary::Container::start(self.docker, body, None).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn has_ended(failure: &DockerError) -> bool { matches!(failure, DockerError::Exited { .. } | DockerError::Missing { .. }) || matches!(failure.status(), Some(404 | 409)) }
