use core::iter;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use futures::future::select;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::helpers::HelperContainer;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project};
use zirbana_registry::PinnedImage;

use crate::PORT;
use crate::server::{ADMINISTRATOR, password_hash};
use crate::statistics::ServerSample;

// --- [VALUES] --------------------------------------------------------------------------

pub const DATA: &str = "/data";
pub const SNAPSHOT: &str = "/data/appendonly.aof";

const USERS: &str = "/tmp/users.acl";
const START: &str = r#"cd "$1"
read -r _ administrator _ password _ < "$2"
kept=${3%-server}.acl
users=$kept; [ -s "$users" ] || users=$2
sed "/^user $administrator /{s/ $password//;s/ o[nf]*/ on $password/;}" "$users" > "$kept.next"
mv "$kept.next" "$kept"
shift 2; chown -R "${1%-server}" .
exec docker-entrypoint.sh "$@""#;

const RECEIVED: &str = "/data/received.rdb";
const REPLACE: &str = r#"rm -rf "$1/replaced"
[ ! -e "$1/appendonlydir" ] || mv "$1/appendonlydir" "$1/replaced"
mv "$2" "$3""#;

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
    pub fn client(self, arguments: &[&str]) -> NEVec<String> { NEVec::from((format!("{self}-cli"), arguments.iter().map(|&argument| argument.to_owned()).collect())) }

    #[must_use]
    pub fn ready(self) -> NEVec<String> { self.client(&["-e", "ping"]) }

    pub async fn sample(self, docker: &Docker, container: &str) -> Result<ServerSample, DockerError> {
        let config = ExecConfig { cmd: Some(self.client(&["-e", "--raw", "INFO", "ALL"]).into()), ..ExecConfig::default() };
        Ok(ServerSample::from_info(&String::from_utf8_lossy(&docker.output(container, config).await?), Timestamp::now()))
    }

    fn answering(self) -> Vec<String> { ["sh".to_owned(), "-c".to_owned(), format!("until {} >/dev/null 2>&1; do sleep 0.05; done", Vec::from(self.ready()).join(" "))].into() }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dataset {
    pub engine: Engine,
    pub captured: Timestamp,
    pub image: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SERVERS]

impl ServerConfig<'_> {
    #[must_use]
    pub fn command(&self) -> NEVec<String> {
        let storage = match self.storage {
            Storage::Cache => ("maxmemory-policy", "allkeys-lru"),
            Storage::Durable => ("appendonly", "yes"),
        };
        let fixed = [("save", ""), ("databases", "1"), ("repl-diskless-sync-delay", "0"), ("shutdown-timeout", "0"), storage];
        let users = ("aclfile", format!("{DATA}/{}.acl", self.engine));
        let settings = iter::once(users).chain(fixed.map(|(setting, value)| (setting, value.to_owned()))).chain(self.max_memory.map(|limit| ("maxmemory", limit.to_string())));
        let shell = ["-ec", START, "sh", DATA, USERS].map(str::to_owned).into_iter().chain([format!("{}-server", self.engine)]);
        NEVec::from(("sh".to_owned(), shell.chain(settings.flat_map(|(setting, value)| [format!("--{setting}"), value])).collect()))
    }

    #[must_use]
    pub fn users(&self) -> Upload {
        let administrator = format!("user {ADMINISTRATOR} on #{} ~* &* +@all\n", password_hash(self.administrator));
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

// --- [RECOVERY]

impl Dataset {
    pub async fn rehearse(&self, docker: &Docker, namespace: &Namespace, image: &str, copy: File) -> Result<u64, DockerError> {
        let (engine, administrator) = (self.engine, SecretString::from(image));
        let config = ServerConfig { engine, storage: Storage::Durable, max_memory: None, administrator: &administrator };
        let env = vec![format!("{}={image}", Engine::PASSWORD_VARIABLE)];
        let host = HostConfig { network_mode: Some("none".to_owned()), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(image.to_owned()), env: Some(env), host_config: Some(host), ..ContainerCreateBody::default() };
        let rehearsing = async |server: &HelperContainer| {
            docker.upload(server.id(), &[config.users()]).await?;
            docker.upload_file(server.id(), SNAPSHOT, copy).await?;
            let serving = async {
                server.run(config.command().into(), UNLIMITED).await?.success(|| format!("{engine}-server")).map_err(DockerError::exited(server.id()))?;
                Err(DockerError::Missing { subject: format!("the {engine} server that loads the copy") })
            };
            let loading = async {
                server.run(engine.answering(), UNLIMITED).await?.success(|| format!("{engine}-cli")).map_err(DockerError::exited(server.id()))?;
                Ok(engine.sample(docker, server.id()).await?.databases.values().filter_map(|space| space.get("keys")).sum())
            };
            select(pin!(serving), pin!(loading)).await.factor_first().0
        };
        HelperContainer::start(docker, namespace, body, None).await?.scoped(rehearsing).await
    }
}

impl Engine {
    pub async fn recover(self, docker: &Docker, namespace: &Namespace, container: &str, copy: File) -> Result<(), DockerError> {
        let held = docker.container(container).await?.ok_or_else(|| DockerError::Missing { subject: container.to_owned() })?;
        let host = HostConfig { network_mode: Some("none".to_owned()), volumes_from: Some(vec![container.to_owned()]), ..HostConfig::default() };
        let body = ContainerCreateBody { image: held.image, user: Some("0".to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        docker.upload_file(container, RECEIVED, copy).await?;
        let replacing = async |beside: &HelperContainer| {
            docker.stop(container).await?;
            let command = ["sh", "-ec", REPLACE, "sh", DATA, RECEIVED, SNAPSHOT].map(str::to_owned).into();
            let replaced = beside.run(command, UNLIMITED).await.and_then(|ran| ran.success(|| "mv".to_owned()).map_err(DockerError::exited(container)));
            let launched = docker.launch(container).await;
            replaced.and(launched).map(drop)
        };
        HelperContainer::start(docker, namespace, body, None).await?.scoped(replacing).await?;
        let answering = ExecConfig { cmd: Some(self.answering()), ..ExecConfig::default() };
        docker.capture(container, answering, None, UNLIMITED).await?.success(|| format!("{self}-cli")).map_err(DockerError::exited(container)).map(drop)
    }
}
