use core::{num::NonZero, pin::pin, time::Duration};

use bollard::models::{ContainerCreateBody, HostConfig};
use futures::future::select;
use itertools::{Itertools, chain};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use uuid::Uuid;
use zirbana_docker::containers::temporary;
use zirbana_docker::{DockerError, ProjectClient};
use zirbana_terminal::process::{CommandError, ExitStatus};

use super::{Container, DATA, NO_EVICTION, ServerConfig, Storage};
use crate::{ADMINISTRATOR, Engine, Login, PORT, Reading, Server, ServerSample, ValkeyError};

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
    pub async fn rehearse(&self, docker: &ProjectClient, image: &str, copy: File) -> Result<ServerSample, ValkeyError> {
        self.loaded(docker, image, HostConfig::default(), copy, async |server, _| server.statistics().await).await
    }

    pub async fn with_server<T, E: From<DockerError> + From<ValkeyError>>(&self, docker: &ProjectClient, image: &str, copy: File, work: impl AsyncFnOnce(Server) -> Result<T, E>) -> Result<T, E> {
        let connected = async |server: Container<'_>, login: Login<'_>| {
            let connecting = async |stream| work(Server::over(stream, login, None).await?).await;
            Ok(docker.with_stream(server.name, PORT, connecting).await)
        };
        self.loaded(docker, image, HostConfig::default(), copy, connected).await?
    }

    async fn loaded<T>(
        &self,
        docker: &ProjectClient,
        image: &str,
        limits: HostConfig,
        copy: File,
        work: impl AsyncFnOnce(Container<'_>, Login<'_>) -> Result<T, DockerError>,
    ) -> Result<T, ValkeyError> {
        let (engine, password) = (self.engine, SecretString::from(self.image.as_str()));
        let administrator = Login { user: ADMINISTRATOR, password: &password };
        let config = ServerConfig { engine, storage: Storage::Durable { volume: None }, administrator, .. };
        let command = config.command()?;
        let host = HostConfig { network_mode: Some("none".to_owned()), ..limits };
        let body = ContainerCreateBody { image: Some(image.to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        let load = async |scratch: &temporary::Container| {
            let server = Container { docker, name: scratch.id(), engine };
            docker.upload(server.name, &config.uploads()).await?;
            docker.upload_file(server.name, &format!("{DATA}/dump.rdb"), copy).await?;
            let serving = async {
                scratch.commands().within(Duration::MAX).exec(command).await?;
                Err(DockerError::missing(format!("the {engine} server that loads the copy")))
            };
            let working = async {
                server.wait_ready().await?;
                work(server, administrator).await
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

impl Container<'_> {
    pub async fn rehearse(&self, dataset: &Dataset, copy: File) -> Result<Rehearsal, ValkeyError> {
        let (image, server) = (self.docker.image_of(self.name).await?.id.to_string(), self.docker.container(self.name).await?);
        let inspection = server.ok_or_else(|| DockerError::missing(format!("container {}", self.name)))?.inspection;
        let command = inspection.config.and_then(|config| config.cmd).unwrap_or_default();
        let option = |name: &str| command.array_windows().find_map(|[option, value]| (option.strip_prefix("--")? == name).then_some(value.as_str()));
        let HostConfig { memory, memory_swap, .. } = inspection.host_config.unwrap_or_default();
        let limits = HostConfig { memory, memory_swap, ..HostConfig::default() };
        let loaded = dataset.loaded(self.docker, &image, limits, copy, async |server, _| server.statistics().await).await;
        let sample = loaded.map_err(|failure| match (failure, memory) {
            (ValkeyError::Docker(ended), Some(limit @ 1..)) if matches!(*ended, DockerError::Exited { source: CommandError { status: ExitStatus::Exited(137), .. }, .. }) =>
                ValkeyError::Memory { container: self.name.to_owned(), limit: limit.cast_unsigned(), source: ended },
            (failure, _) => failure,
        })?;
        let used_memory = sample.info.get("used_memory").and_then(Reading::number).ok_or_else(|| DockerError::missing("memory use of the server that loaded the copy"))?;
        let exceeded = option("maxmemory").and_then(|bytes| bytes.parse::<NonZero<u64>>().ok()).filter(|limit| used_memory > limit.get());
        let capacity = match (exceeded, option("maxmemory-policy")) {
            (None, _) => Capacity::Sufficient,
            (Some(limit), None | Some(NO_EVICTION)) => Capacity::Exhausted { limit },
            (Some(limit), Some(_)) => Capacity::Evicting { limit },
        };
        Ok(Rehearsal { keys: sample.keys(), used_memory, capacity })
    }
}

// --- [VOLUMES]

struct Datasets {
    serving: NEVec<String>,
    replaced: Vec<String>,
}

impl Datasets {
    async fn read(server: Container<'_>) -> Result<Self, ValkeyError> {
        let record = server.docker.read_file(server.name, &format!("{DATA}/datasets")).await?.unwrap_or_default();
        let record = String::from_utf8_lossy(&record);
        let mut lines = record.lines().map(|line| line.split_ascii_whitespace().map(str::to_owned).collect::<Vec<_>>());
        let serving = lines.next().and_then(NEVec::try_from_vec).ok_or_else(|| ValkeyError::NotDurable { container: server.name.to_owned() })?;
        Ok(Self { serving, replaced: lines.next().unwrap_or_default() })
    }

    fn below(&self, dataset: &str) -> Vec<&String> { self.serving.iter().filter(|other| *other != dataset).collect() }
}

#[derive(Clone, Copy)]
enum Position {
    Absent,
    Staged,
    Serving,
    Replaced,
}

struct DataVolume<'helper>(&'helper temporary::Container);

impl DataVolume<'_> {
    async fn run(&self, script: &str, argument: &str) -> Result<(), DockerError> { self.0.commands().within(Duration::MAX).exec(["sh", "-ec", script, "sh", argument]).await.map(drop) }

    async fn record<'name>(&self, serving: impl IntoIterator<Item = &'name String>, replaced: impl IntoIterator<Item = &'name String>) -> Result<(), DockerError> {
        let record = format!("{}\n{}\n", serving.into_iter().join(" "), replaced.into_iter().join(" "));
        self.run(r#"printf %s "$1" > datasets.next; sync datasets.next; mv -- datasets.next datasets; sync ."#, &record).await
    }

    async fn discard(&self, dataset: &str) -> Result<(), DockerError> { self.run(r#"rm -rf -- "$1.next"; [ ! -d "$1" ] || mv -- "$1" "$1.next"; rm -rf -- "$1.next""#, dataset).await }
}

// --- [RESTORES]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Refusal {
    #[display("has no complete copy on the server. Stage it first")]
    Unstaged,
    #[display("cannot go on, as the server serves `{serving}` by now. Make another one for the present data")]
    Changed { serving: String },
    #[display("replaced the data of the server, and clients may have changed them since. To replace these, restore a copy under a new ID")]
    Installed,
    #[display("keeps the former data until the server has answered with `{awaited}`. Install that copy, or undo its restore")]
    Open { awaited: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(rename = "DatasetRestoration")]
pub struct Restoration {
    pub id: Uuid,
    pub former: String,
}

impl Restoration {
    pub async fn of(server: Container<'_>) -> Result<Self, ValkeyError> { Ok(Self { id: Uuid::now_v7(), former: Datasets::read(server).await?.serving.first().clone() }) }

    pub fn former_directory(&self) -> String { format!("{DATA}/{}", self.former) }

    fn dataset(&self) -> String { format!("restore-{}", self.id) }

    // --- [COPY]

    pub async fn stage(&self, server: Container<'_>, copy: File) -> Result<(), ValkeyError> {
        const PUBLISH: &str = r#"printf 'file appendonly.aof.1.base.rdb seq 1 type b\n' > "$1.next/appendonly.aof.manifest"
sync "$1.next"/* "$1.next"
mv -- "$1.next" "$1"
sync ."#;
        let dataset = self.dataset();
        let staging = async |volume: DataVolume<'_>, _, position| match position {
            Position::Absent => {
                volume.discard(&dataset).await?;
                server.docker.upload_file(volume.0.id(), &format!("{DATA}/{dataset}.next/appendonly.aof.1.base.rdb"), copy).await?;
                Ok(volume.run(PUBLISH, &dataset).await?)
            }
            Position::Staged | Position::Serving | Position::Replaced => Ok(()),
        };
        self.advance(server, staging).await
    }

    pub async fn staged(&self, server: Container<'_>) -> Result<(), ValkeyError> { self.advance(server, async |_: DataVolume<'_>, datasets, position| self.require_copy(&datasets, position)).await }

    fn require_copy(&self, datasets: &Datasets, position: Position) -> Result<(), ValkeyError> {
        match position {
            Position::Absent => Err(self.refused(Refusal::Unstaged)),
            Position::Staged if *datasets.serving.first() == self.former => Ok(()),
            Position::Serving => Ok(()),
            Position::Staged | Position::Replaced => Err(self.changed(datasets)),
        }
    }

    // --- [EXCHANGE]

    pub async fn install(&self, server: Container<'_>) -> Result<(), ValkeyError> {
        let dataset = self.dataset();
        let installing = async |volume: DataVolume<'_>, datasets: Datasets, position| {
            self.require_copy(&datasets, position)?;
            let below = datasets.below(&dataset);
            volume.record(chain!([&dataset], below.iter().copied()), &datasets.replaced).await?;
            if let Err(ended) = server.serve(&dataset).await? {
                let log = server.docker.tail_logs(server.name, 8, Duration::from_mins(1)).await?;
                return Err(ValkeyError::Unloaded { id: self.id, log, source: Box::new(ended) });
            }
            Ok(volume.record([&dataset], chain!(below, &datasets.replaced)).await?)
        };
        self.advance(server, installing).await
    }

    pub async fn undo(&self, server: Container<'_>) -> Result<(), ValkeyError> {
        let dataset = self.dataset();
        let undoing = async |volume: DataVolume<'_>, datasets: Datasets, position| {
            let below = match position {
                Position::Absent | Position::Staged | Position::Serving => datasets.below(&dataset),
                Position::Replaced => return Err(self.changed(&datasets)),
            };
            let former = *below.first().ok_or_else(|| self.refused(Refusal::Installed))?;
            volume.record(below, &datasets.replaced).await?;
            drop(server.serve(former).await?);
            Ok(volume.discard(&dataset).await?)
        };
        self.advance(server, undoing).await
    }

    pub async fn settle(&self, server: Container<'_>) -> Result<bool, ValkeyError> {
        match self.undo(server).await {
            Err(ValkeyError::Restore { refusal: Refusal::Installed, .. }) => self.install(server).await.map(|()| true),
            undone => undone.map(|()| false),
        }
    }

    pub async fn forget(&self, server: Container<'_>) -> Result<(), ValkeyError> {
        let forgetting = async |volume: DataVolume<'_>, datasets: Datasets, position| {
            let awaited = match (position, datasets.serving.split_first()) {
                (Position::Absent | Position::Staged, _) => self.dataset(),
                (Position::Serving | Position::Replaced, (_, [])) => return Ok(volume.discard(&self.former).await?),
                (Position::Serving | Position::Replaced, (serving, _)) => serving.clone(),
            };
            Err(self.refused(Refusal::Open { awaited }))
        };
        self.advance(server, forgetting).await
    }

    async fn advance<T>(&self, server: Container<'_>, work: impl AsyncFnOnce(DataVolume<'_>, Datasets, Position) -> Result<T, ValkeyError>) -> Result<T, ValkeyError> {
        let (datasets, dataset) = (Datasets::read(server).await?, self.dataset());
        let image = server.docker.image_of(server.name).await?.id.to_string();
        let host = HostConfig { network_mode: Some("none".to_owned()), volumes_from: Some(vec![server.name.to_owned()]), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), working_dir: Some(DATA.to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        let working = async |helper: &temporary::Container| {
            let position = match datasets.serving.first() {
                serving if *serving == dataset => Position::Serving,
                _ if chain!(&datasets.serving, &datasets.replaced).contains(&dataset) => Position::Replaced,
                _ => server.docker.file_status(helper.id(), &format!("{DATA}/{dataset}")).await?.map_or(Position::Absent, |_| Position::Staged),
            };
            match work(DataVolume(helper), datasets, position).await {
                Err(ValkeyError::Docker(failure)) => Err(*failure),
                outcome => Ok(outcome),
            }
        };
        temporary::Container::start(server.docker, body, None).await?.scoped(working).await?
    }

    // --- [REFUSALS]

    fn changed(&self, datasets: &Datasets) -> ValkeyError { self.refused(Refusal::Changed { serving: datasets.serving.first().clone() }) }

    const fn refused(&self, refusal: Refusal) -> ValkeyError { ValkeyError::Restore { id: self.id, refusal } }
}

impl Container<'_> {
    async fn serve(&self, dataset: &str) -> Result<Result<(), DockerError>, DockerError> {
        let serving = async {
            match self.docker.commands(self.name).exec(self.engine.administrative(&["-e", "CONFIG", "GET", "appenddirname"])).await {
                Ok(answer) if answer.trim_ascii_end().ends_with(dataset.as_bytes()) => (),
                Ok(_) | Err(_) => self.docker.restart(self.name).await?,
            }
            self.wait_ready().await
        };
        match serving.await {
            Err(ended) if matches!(ended, DockerError::Exited { .. } | DockerError::Missing { .. }) || matches!(ended.status(), Some(404 | 409)) => Ok(Err(ended)),
            served => served.map(Ok),
        }
    }
}
