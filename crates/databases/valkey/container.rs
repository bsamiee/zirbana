use core::{num::NonZero, pin::pin, time::Duration};

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use futures::future::select;
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator, iter::once};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project, containers::helpers::HelperContainer, projects::Namespace};
use zirbana_docker::{containers::exec::Limits, containers::files::Upload};
use zirbana_registry::PinnedImage;

use crate::server::{ADMINISTRATOR, acl_rules};
use crate::{PORT, ServerSample};

// --- [VALUES] --------------------------------------------------------------------------

pub const DATA: &str = "/data";
pub const SNAPSHOT: &str = "/data/appendonly.aof";

const USERS: &str = "/tmp/users.acl";
const UNLIMITED: Limits = Limits { within: Duration::MAX, .. };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, Serialize, Deserialize)]
#[display(rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Valkey,
    Redis,
}

impl Engine {
    pub const PASSWORD_VARIABLE: &str = "REDISCLI_AUTH";

    #[must_use]
    pub fn client(self, arguments: &[&str]) -> NEVec<String> { once(format!("{self}-cli")).chain(arguments.iter().copied().map(str::to_owned)).collect() }

    #[must_use]
    pub fn ready(self) -> NEVec<String> { self.client(&["-e", "ping"]) }

    pub async fn sample(self, docker: &Docker, container: &str) -> Result<ServerSample, DockerError> {
        let config = ExecConfig { cmd: Some(self.client(&["-e", "--raw", "INFO", "ALL"]).into()), ..ExecConfig::default() };
        Ok(ServerSample::from_info(&String::from_utf8_lossy(&docker.output(container, config).await?), Timestamp::now()))
    }

    pub async fn recover(self, docker: &Docker, namespace: &Namespace, container: &str, copy: File) -> Result<(), DockerError> {
        let image = docker.image_of(container).await?.id.to_string();
        let host = HostConfig { network_mode: Some("none".to_owned()), volumes_from: Some(vec![container.to_owned()]), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), working_dir: Some(DATA.to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        docker.upload_file(container, &format!("{DATA}/received"), copy).await?;
        let replace = async |helper: &HelperContainer| {
            docker.stop(container).await?;
            let script = format!("rm -rf replaced; [ ! -e appendonlydir ] || mv appendonlydir replaced; mv received {SNAPSHOT}");
            let replaced = helper.run(vec!["sh".to_owned(), "-ec".to_owned(), script], UNLIMITED).await.and_then(|output| output.success(|| "mv".to_owned()).map_err(DockerError::exited(container)));
            replaced.and(docker.launch(container).await).map(drop)
        };
        HelperContainer::start(docker, namespace, body, None).await?.scoped(replace).await?;
        self.wait_ready(docker, container).await
    }

    async fn wait_ready(self, docker: &Docker, container: &str) -> Result<(), DockerError> {
        let script = format!("until {} >/dev/null 2>&1; do sleep 0.05; done", self.ready().as_ref().join(" "));
        let config = ExecConfig { cmd: Some(vec!["sh".to_owned(), "-c".to_owned(), script]), ..ExecConfig::default() };
        docker.capture(container, config, None, UNLIMITED).await?.success(|| format!("{self}-cli")).map_err(DockerError::exited(container)).map(drop)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    Cache,
    Durable,
}

#[derive(Debug, Clone, Copy)]
pub struct ServerConfig<'password> {
    pub engine: Engine,
    pub storage: Storage,
    pub max_memory: Option<NonZero<u64>>,
    pub administrator: &'password SecretString,
}

impl ServerConfig<'_> {
    #[must_use]
    pub fn command(&self) -> NEVec<String> {
        const START: &str = r#"cd "$1"
read -r _ administrator _ password _ < "$2"
kept=${3%-server}.acl
users=$kept; [ -s "$users" ] || users=$2
sed "/^user $administrator /{s/ $password//;s/ o[nf]*/ on $password/;}" "$users" > "$kept.next"
mv "$kept.next" "$kept"
shift 2; chown -R "${1%-server}" .
exec docker-entrypoint.sh "$@""#;
        let storage = match self.storage {
            Storage::Cache => ["--maxmemory-policy", "allkeys-lru"],
            Storage::Durable => ["--appendonly", "yes"],
        };
        let shell = once("sh").chain(["-ec", START, "sh", DATA, USERS]).map(str::to_owned);
        let server = [format!("{}-server", self.engine), "--aclfile".to_owned(), format!("{DATA}/{}.acl", self.engine)];
        let settings = ["--save", "", "--databases", "1", "--repl-diskless-sync-delay", "0", "--shutdown-timeout", "0"];
        let memory = self.max_memory.map(|limit| ["--maxmemory".to_owned(), limit.to_string()]);
        shell.chain(server).chain(settings.into_iter().chain(storage).map(str::to_owned)).chain(memory.into_iter().flatten()).collect()
    }

    #[must_use]
    pub fn users(&self) -> Upload {
        let administrator = format!("user {ADMINISTRATOR} {}\n", acl_rules(ADMINISTRATOR, &[self.administrator], ""));
        Upload { path: USERS.to_owned(), uid: 999, bytes: administrator.into_bytes().into(), .. }
    }

    #[must_use]
    pub fn container(&self, project: &Project, name: &str, image: PinnedImage, published: Option<NonZero<u16>>) -> ContainerSpec {
        let source = (self.storage == Storage::Durable).then(|| project.container_name(name));
        let volume = Mount { target: Some(DATA.to_owned()), source, typ: Some(MountType::VOLUME), ..Mount::default() };
        let host = HostConfig { init: Some(true), mounts: Some(vec![volume]), ..HostConfig::default() };
        let env = vec![format!("{}={}", Engine::PASSWORD_VARIABLE, self.administrator.expose_secret())];
        let body = ContainerCreateBody { cmd: Some(self.command().into()), env: Some(env), host_config: Some(host), ..ContainerCreateBody::default() };
        let probe = Probe { check: Some(Check::Command(self.engine.ready())), .. };
        ContainerSpec { probe, uploads: vec![self.users()], ..ContainerSpec::service(project, name, image, &[(PORT, published)], body) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dataset {
    pub engine: Engine,
    pub captured: Timestamp,
    pub image: String,
}

impl Dataset {
    pub async fn rehearse(&self, docker: &Docker, namespace: &Namespace, image: &str, copy: File) -> Result<u64, DockerError> {
        let (engine, administrator) = (self.engine, SecretString::from(image));
        let config = ServerConfig { engine, storage: Storage::Durable, max_memory: None, administrator: &administrator };
        let env = vec![format!("{}={image}", Engine::PASSWORD_VARIABLE)];
        let host = HostConfig { network_mode: Some("none".to_owned()), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(image.to_owned()), env: Some(env), host_config: Some(host), ..ContainerCreateBody::default() };
        let load = async |server: &HelperContainer| {
            docker.upload(server.id(), &[config.users()]).await?;
            docker.upload_file(server.id(), SNAPSHOT, copy).await?;
            let serving = async {
                server.run(config.command().into(), UNLIMITED).await?.success(|| format!("{engine}-server")).map_err(DockerError::exited(server.id()))?;
                Err(DockerError::Missing { subject: format!("the {engine} server that loads the copy") })
            };
            let count_keys = async {
                engine.wait_ready(docker, server.id()).await?;
                Ok(engine.sample(docker, server.id()).await?.databases.values().filter_map(|database| database.get("keys")).sum())
            };
            select(pin!(serving), pin!(count_keys)).await.factor_first().0
        };
        HelperContainer::start(docker, namespace, body, None).await?.scoped(load).await
    }
}
