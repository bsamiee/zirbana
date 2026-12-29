use core::{num::NonZero, pin::pin, time::Duration};
use std::io;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use futures::future::select;
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator, iter::once};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project, containers::temporary, projects::Namespace};
use zirbana_docker::{
    containers::exec::Limits,
    containers::files::{Upload, UploadChange},
};
use zirbana_registry::PinnedImage;

use crate::server::{ADMINISTRATOR, acl_rules};
use crate::{PORT, ServerSample};

// --- [VALUES] --------------------------------------------------------------------------

pub const DATA: &str = "/data";
pub const SNAPSHOT: &str = "/data/appendonly.aof";

const LOGIN: &str = "/tmp/administrator";
const UNLIMITED: Limits = Limits { within: Duration::MAX, .. };
const USERS: &str = "/tmp/users.acl";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, Serialize, Deserialize, schemars::JsonSchema)]
#[display(rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Valkey,
    Redis,
}

impl Engine {
    pub const PASSWORD_VARIABLE: &str = "REDISCLI_AUTH";

    #[must_use]
    pub fn ready(self) -> NEVec<String> { self.administrative(&["-e", "ping"]) }

    fn administrative(self, arguments: &[&str]) -> NEVec<String> {
        const OPEN: &str = r#"user=$2; client=$3
[ ! -r "$1" ] || { IFS= read -r user && IFS= read -r REDISCLI_AUTH && export REDISCLI_AUTH; } < "$1"
shift 3
exec "$client" --user "$user" "$@""#;
        once("sh".to_owned()).chain(["-ec", OPEN, "sh", LOGIN, ADMINISTRATOR].map(str::to_owned)).chain([format!("{self}-cli")]).chain(arguments.iter().copied().map(str::to_owned)).collect()
    }

    pub async fn sample(self, docker: &Docker, container: &str) -> Result<ServerSample, DockerError> {
        let config = ExecConfig { cmd: Some(self.administrative(&["-e", "--raw", "INFO", "ALL"]).into()), ..ExecConfig::default() };
        Ok(ServerSample::from_info(&String::from_utf8_lossy(&docker.output(container, config).await?), Timestamp::now()))
    }

    pub async fn recover(self, docker: &Docker, namespace: &Namespace, container: &str, copy: File) -> Result<(), DockerError> {
        let id = Timestamp::now().as_nanosecond().to_string();
        self.stage_restore(docker, namespace, container, &id, copy).await?;
        self.install_restore(docker, namespace, container, &id).await
    }

    pub async fn stage_restore(self, docker: &Docker, namespace: &Namespace, container: &str, id: &str, copy: File) -> Result<(), DockerError> {
        let label = restoration(id)?;
        let upload = async |volume: &temporary::Container| {
            let path = format!("{DATA}/{label}");
            match docker.file_status(volume.id(), &format!("{path}/incoming")).await? {
                Some(_) => Ok(()),
                None if docker.file_status(volume.id(), &format!("{path}/former")).await?.is_some() => Ok(()),
                None => {
                    shell(volume, "mkdir -p -- \"$1\"", &label).await?;
                    docker.upload_file(volume.id(), &format!("{path}/incoming.next"), copy).await?;
                    shell(volume, r#"mv -- "$1/incoming.next" "$1/incoming""#, &label).await
                }
            }
        };
        mounted(docker, namespace, container).await?.scoped(upload).await
    }

    pub async fn install_restore(self, docker: &Docker, namespace: &Namespace, container: &str, id: &str) -> Result<(), DockerError> {
        let label = restoration(id)?;
        let replace = async |volume: &temporary::Container| {
            match docker.file_status(volume.id(), &format!("{DATA}/{label}/incoming")).await? {
                Some(_) => {
                    docker.stop(container).await?;
                    shell(volume, include_str!("container/restore.sh"), &label).await?;
                }
                None => shell(volume, r#"[ -d "$1/former" ]"#, &label).await?,
            }
            docker.launch(container).await?;
            self.wait_ready(docker, container).await
        };
        mounted(docker, namespace, container).await?.scoped(replace).await
    }

    pub async fn forget(self, docker: &Docker, namespace: &Namespace, container: &str, id: &str) -> Result<(), DockerError> {
        let label = restoration(id)?;
        let remove = async |volume: &temporary::Container| {
            shell(
                volume,
                r#"[ ! -d "$1/former" ] || [ ! -e "$1/incoming" ] || exit 1
rm -rf -- "$1""#,
                &label,
            )
            .await
        };
        mounted(docker, namespace, container).await?.scoped(remove).await
    }

    async fn wait_ready(self, docker: &Docker, container: &str) -> Result<(), DockerError> {
        let script = "until \"$@\" >/dev/null 2>&1; do sleep 0.05; done";
        let command = ["sh", "-c", script, "sh"].map(str::to_owned).into_iter().chain(self.ready()).collect();
        let config = ExecConfig { cmd: Some(command), ..ExecConfig::default() };
        docker.capture(container, config, None, Limits { .. }).await?.success(|| format!("{self}-cli")).map_err(DockerError::exited(container)).map(drop)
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
    pub fn command<'setting>(&self, options: impl IntoIterator<Item = (&'setting str, String)>) -> NEVec<String> {
        const START: &str = r#"cd "$1"
for former in restore-*/former; do
    [ ! -d "$former" ] || [ ! -e "${former%/*}/incoming" ] || exit 1
done
kept=${4%-server}.acl
users=$kept; [ -s "$users" ] || users=/dev/null
[ -z "$3" ] || {
    rm -f -- "$3"
    set -- "$@" --dbfilename "$3"
    [ -f "$2.started" ] || [ ! -f cache.engine ] || [ "$(cat cache.engine)" = "$kept" ] || users=/dev/null
}
awk 'NR == FNR { seeded[$1,$2] = 1 } NR == FNR || !(($1,$2) in seeded)' "$2" "$users" > "$kept.next"
mv "$kept.next" "$kept"
[ -z "$3" ] || {
    : > "$2.started"
    printf '%s\n' "$kept" > cache.engine.next
    mv cache.engine.next cache.engine
}
shift 3; chown -R "${1%-server}" .
exec docker-entrypoint.sh "$@""#;
        let (storage, disposable) = match self.storage {
            Storage::Cache => (["--maxmemory-policy", "allkeys-lru"], "cache.rdb"),
            Storage::Durable => (["--appendonly", "yes"], ""),
        };
        let shell = once("sh").chain(["-ec", START, "sh", DATA, USERS, disposable]).map(str::to_owned);
        let server = [format!("{}-server", self.engine), "--aclfile".to_owned(), format!("{DATA}/{}.acl", self.engine)];
        let settings = ["--save", "", "--databases", "1", "--repl-diskless-sync-delay", "0", "--shutdown-timeout", "0"];
        let memory = self.max_memory.map(|limit| ["--maxmemory".to_owned(), limit.to_string()]);
        let options = options.into_iter().flat_map(|(name, value)| [format!("--{name}"), value]);
        shell.chain(server).chain(settings.into_iter().chain(storage).map(str::to_owned)).chain(memory.into_iter().flatten()).chain(options).collect()
    }

    #[must_use]
    pub fn users(&self) -> Upload { acl_seed((ADMINISTRATOR, self.administrator), None) }

    #[must_use]
    pub fn container(&self, project: &Project, name: &str, image: PinnedImage, published: Option<NonZero<u16>>) -> ContainerSpec {
        let source = (self.storage == Storage::Durable).then(|| project.container_name(name));
        let volume = Mount { target: Some(DATA.to_owned()), source, typ: Some(MountType::VOLUME), ..Mount::default() };
        let host = HostConfig { init: Some(true), mounts: Some(vec![volume]), ..HostConfig::default() };
        let env = vec![format!("{}={}", Engine::PASSWORD_VARIABLE, self.administrator.expose_secret())];
        let body = ContainerCreateBody { cmd: Some(self.command([]).into()), env: Some(env), host_config: Some(host), ..ContainerCreateBody::default() };
        let probe = Probe { check: Some(Check::Command(self.engine.ready())), .. };
        ContainerSpec { probe, uploads: vec![self.users()], ..ContainerSpec::service(project, name, image, &[(PORT, published)], body) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Dataset {
    pub engine: Engine,
    #[schemars(with = "String", extend("format" = "date-time"))]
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
        let load = async |server: &temporary::Container| {
            docker.upload(server.id(), &[config.users()]).await?;
            docker.upload_file(server.id(), SNAPSHOT, copy).await?;
            let serving = async {
                server.run(config.command([]).into(), UNLIMITED).await?.success(|| format!("{engine}-server")).map_err(DockerError::exited(server.id()))?;
                Err(DockerError::Missing { subject: format!("the {engine} server that loads the copy") })
            };
            let count_keys = async {
                engine.wait_ready(docker, server.id()).await?;
                Ok(engine.sample(docker, server.id()).await?.databases.values().filter_map(|database| database.get("keys")).sum())
            };
            select(pin!(serving), pin!(count_keys)).await.factor_first().0
        };
        temporary::Container::start(docker, namespace, body, None).await?.scoped(load).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ADMINISTRATORS]

#[must_use]
pub fn administration((user, password): (&str, &SecretString), former: Option<(&str, &SecretString)>) -> [Upload; 2] {
    [acl_seed((user, password), former), administration_file(LOGIN, format!("{user}\n{}\n", password.expose_secret()))]
}

pub async fn administrator(docker: &Docker, namespace: &Namespace, container: &str) -> Result<Option<(String, SecretString)>, DockerError> {
    let login = docker.read_file(namespace, container, LOGIN, Limits { .. }).await?;
    Ok(login.as_ref().and_then(|file| {
        let mut lines = str::from_utf8(file).ok()?.lines();
        Some((lines.next()?.to_owned(), lines.next()?.into()))
    }))
}

fn acl_seed((active, password): (&str, &SecretString), former: Option<(&str, &SecretString)>) -> Upload {
    let entry = |user: &str, passwords: &[&SecretString]| format!("user {user} {}\n", acl_rules(None, passwords));
    let (seed, retained) = match former {
        Some((user, previous)) if user == active => (entry(active, &[password, previous]), None),
        Some((user, previous)) => (entry(active, &[password]), Some(entry(user, &[previous]))),
        None => (entry(active, &[password]), None),
    };
    let disable = active != ADMINISTRATOR && former.is_none_or(|(user, _)| user != ADMINISTRATOR);
    administration_file(USERS, [Some(seed), retained, disable.then(|| format!("user {ADMINISTRATOR} reset\n"))].into_iter().flatten().collect())
}

fn administration_file(path: &str, contents: String) -> Upload { Upload { path: path.to_owned(), uid: 999, bytes: contents.into_bytes().into(), on_change: UploadChange::Keep, .. } }

// --- [RESTORATION]

fn restoration(id: &str) -> Result<String, DockerError> {
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-'))
        .then(|| format!("restore-{id}"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "expected a hexadecimal restoration identity").into())
}

async fn mounted(docker: &Docker, namespace: &Namespace, container: &str) -> Result<temporary::Container, DockerError> {
    let image = docker.image_of(container).await?.id.to_string();
    let host = HostConfig { network_mode: Some("none".to_owned()), volumes_from: Some(vec![container.to_owned()]), ..HostConfig::default() };
    let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), working_dir: Some(DATA.to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
    temporary::Container::start(docker, namespace, body, None).await
}

async fn shell(volume: &temporary::Container, source: &str, label: &str) -> Result<(), DockerError> {
    let command = ["sh", "-ec", source, "sh", label].map(str::to_owned).into();
    volume.run(command, Limits { .. }).await?.success(|| format!("restore {label}")).map_err(DockerError::exited(volume.id())).map(drop)
}
