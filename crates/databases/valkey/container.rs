use core::net::{IpAddr, Ipv4Addr};
use core::{iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator, iter::once};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWrite;
use tokio::net::TcpStream;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::{exec::Limits, files::FileOwner, files::FileUpdate, files::Upload, files::UploadChange, ports::endpoint};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Namespace, Project};
use zirbana_registry::PinnedImage;

use crate::acl::{CommandOverrides, Rules};
use crate::{ADMINISTRATOR, Changes, Endpoint, Grant, PORT, Scope, Server, ServerSample, Snapshot, ValkeyError};

// --- [MODULES] -------------------------------------------------------------------------

mod recovery;

// --- [VALUES] --------------------------------------------------------------------------

pub const DATA: &str = "/data";

const LOGIN: &str = "/tmp/administrator";
const UNLIMITED: Limits = Limits { within: Duration::MAX, .. };
const USERS: &str = "/tmp/users.acl";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONFIGURATION]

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
        const SIGN_IN: &str = r#"{ IFS= read -r user && IFS= read -r REDISCLI_AUTH; } < "$1"
export REDISCLI_AUTH
client=$2
shift 2
exec "$client" --user "$user" "$@""#;
        once("sh".to_owned()).chain(["-ec", SIGN_IN, "sh", LOGIN].map(str::to_owned)).chain([format!("{self}-cli")]).chain(arguments.iter().copied().map(str::to_owned)).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    Cache,
    Durable,
    Memory,
}

#[derive(Debug, Clone)]
pub struct ServerConfig<'login> {
    pub engine: Engine,
    pub storage: Storage,
    pub max_memory: Option<NonZero<u64>> = None,
    pub administrator: (&'login str, &'login SecretString),
    pub former_administrator: Option<(&'login str, &'login SecretString)> = None,
    pub settings: BTreeMap<String, String> = BTreeMap::new(),
}

impl ServerConfig<'_> {
    #[must_use]
    pub fn command(&self) -> NEVec<String> {
        let (storage, disposable) = match self.storage {
            Storage::Cache => (["--maxmemory-policy", "allkeys-lru"], "cache.rdb"),
            Storage::Durable => (["--appendonly", "yes"], ""),
            Storage::Memory => (["--appendonly", "no"], ""),
        };
        let shell = once("sh").chain(["-ec", include_str!("container/start.sh"), "sh", DATA, USERS, disposable]).map(str::to_owned);
        let server = [format!("{}-server", self.engine), "--aclfile".to_owned(), format!("{DATA}/{}.acl", self.engine)];
        let fixed = ["--save", "", "--databases", "1", "--repl-diskless-sync-delay", "0", "--shutdown-timeout", "0"];
        let memory = self.max_memory.map(|limit| ["--maxmemory".to_owned(), limit.to_string()]);
        let settings = self.settings.iter().flat_map(|(name, value)| [format!("--{name}"), value.clone()]);
        shell.chain(server).chain(fixed.into_iter().chain(storage).map(str::to_owned)).chain(memory.into_iter().flatten()).chain(settings).collect()
    }

    #[must_use]
    pub fn uploads(&self) -> [Upload; 2] { administration(self.administrator, self.former_administrator.map(|(user, password)| (user, Some(password)))) }

    #[must_use]
    pub fn container(&self, project: &Project, name: &str, image: PinnedImage, published: Option<NonZero<u16>>) -> ContainerSpec {
        let (kind, source) = match self.storage {
            Storage::Cache => (MountType::VOLUME, None),
            Storage::Durable => (MountType::VOLUME, Some(project.container_name(name))),
            Storage::Memory => (MountType::TMPFS, None),
        };
        let data = Mount { target: Some(DATA.to_owned()), source, typ: Some(kind), ..Mount::default() };
        let host = HostConfig { init: Some(true), mounts: Some(vec![data]), ..HostConfig::default() };
        let body = ContainerCreateBody { cmd: Some(self.command().into()), host_config: Some(host), ..ContainerCreateBody::default() };
        let probe = Probe { check: Some(Check::Command(self.engine.ready())), .. };
        ContainerSpec { probe, uploads: self.uploads().into(), ..ContainerSpec::service(project, name, image, &[(PORT, published)], body) }
    }
}

// --- [SERVERS]

#[derive(Debug, Clone, Copy)]
pub struct Container<'server> {
    pub docker: &'server Docker,
    pub namespace: &'server Namespace,
    pub name: &'server str,
    pub engine: Engine,
}

impl Container<'_> {
    async fn port(&self) -> Result<NonZero<u16>, DockerError> {
        let container = self.docker.container(self.name).await?;
        let on_loopback = |address: &IpAddr| [Ipv4Addr::LOCALHOST, Ipv4Addr::UNSPECIFIED].iter().any(|loopback| address == loopback);
        let socket = container.and_then(|container| endpoint(&container, PORT, on_loopback));
        socket.and_then(|socket| NonZero::new(socket.port())).ok_or_else(|| DockerError::Missing { subject: format!("published port {PORT} of container {}", self.name) })
    }

    pub async fn connected<T, E: From<DockerError> + From<ValkeyError>>(&self, login: (&str, &SecretString), timeout: Duration, work: impl AsyncFnOnce(Server) -> Result<T, E>) -> Result<T, E> {
        let connecting = async |port| work(Server::connect(&Endpoint::loopback(port), login, timeout).await?).await;
        self.docker.with_loopback(self.port().await?, connecting).await
    }

    pub async fn reconcile(&self, login: (&str, &SecretString), timeout: Duration, changes: &Changes<'_>) -> Result<(), NEVec<ValkeyError>> {
        self.connected(login, timeout, async |server| Ok::<_, ValkeyError>(server.reconcile(changes).await)).await.map_err(NEVec::new)?
    }

    pub async fn snapshot<T, E: From<DockerError> + From<ValkeyError>>(&self, login: (&str, &SecretString), work: impl AsyncFnOnce(Dataset, Snapshot<TcpStream>) -> Result<T, E>) -> Result<T, E> {
        let image = self.docker.image_of(self.name).await?.portable();
        let copying = async |port: NonZero<u16>| {
            let connection = TcpStream::connect((Ipv4Addr::LOCALHOST, port.get())).await.map_err(|source| ValkeyError::Snapshot { source })?;
            let snapshot = Snapshot::take(connection, login).await?;
            work(Dataset { engine: self.engine, captured: snapshot.captured, image }, snapshot).await
        };
        self.docker.with_loopback(self.port().await?, copying).await
    }

    pub async fn copy(&self, login: (&str, &SecretString), output: &mut (impl AsyncWrite + Unpin)) -> Result<Dataset, ValkeyError> {
        self.snapshot(login, async |dataset, snapshot| snapshot.write(output).await.map(|_| dataset)).await
    }

    // --- [STATISTICS]

    pub async fn statistics(&self) -> Result<ServerSample, DockerError> {
        let info = self.execute(self.engine.administrative(&["-e", "--raw", "INFO", "ALL"]), Limits { .. }).await?;
        Ok(ServerSample::from_info(&String::from_utf8_lossy(&info), Timestamp::now()))
    }

    async fn wait_ready(&self) -> Result<(), DockerError> {
        let polling = once("sh").chain(["-c", "until \"$@\" >/dev/null 2>&1; do sleep 0.05; done", "sh"]).map(str::to_owned).chain(self.engine.ready());
        self.execute(polling.collect(), UNLIMITED).await.map(drop)
    }

    async fn execute(&self, command: NEVec<String>, limits: Limits) -> Result<Vec<u8>, DockerError> {
        let output = self.docker.capture(self.name, ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }, None, limits).await?;
        output.success(|| format!("{}-cli", self.engine)).map_err(DockerError::exited(self.name))
    }

    // --- [ADMINISTRATORS]

    pub async fn administrator(&self) -> Result<Option<(String, SecretString)>, ValkeyError> {
        let login = self.docker.read_file(self.namespace, self.name, LOGIN, Limits { .. }).await?;
        Ok(login.as_deref().and_then(|file| {
            let mut lines = str::from_utf8(file).ok()?.lines();
            Some((lines.next()?.to_owned(), lines.next()?.into()))
        }))
    }

    pub async fn issue_administrator(&self, former: (&str, &SecretString), next: (&str, &SecretString), timeout: Duration) -> Result<(), NEVec<ValkeyError>> {
        let passwords = iter::once(next.1).chain((former.0 == next.0).then_some(former.1)).collect();
        self.reconcile(former, timeout, &Changes { grants: vec![Grant { user: next.0, scope: Scope::Server, passwords }], .. }).await?;
        self.connected(next, timeout, async |_| Ok::<_, ValkeyError>(())).await.map_err(NEVec::new)?;
        self.replace_files(administration(next, Some((former.0, Some(former.1))))).await
    }

    pub async fn retire_administrator(&self, active: (&str, &SecretString), former: &str, timeout: Duration) -> Result<(), NEVec<ValkeyError>> {
        self.replace_files(administration(active, Some((former, None)))).await?;
        let grants = vec![Grant { user: active.0, scope: Scope::Server, passwords: vec![active.1] }];
        self.reconcile(active, timeout, &Changes { grants, revoked_users: vec![former], .. }).await
    }

    async fn replace_files(&self, uploads: [Upload; 2]) -> Result<(), NEVec<ValkeyError>> {
        let update = FileUpdate { uploads: uploads.into(), .. };
        self.docker.update_files(self.namespace, self.name, &update).await.map_err(|failure| NEVec::new(failure.into()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn administration(login: (&str, &SecretString), former: Option<(&str, Option<&SecretString>)>) -> [Upload; 2] {
    let mut users = BTreeMap::from([(ADMINISTRATOR, Vec::<&SecretString>::new())]);
    iter::once((login.0, Some(login.1))).chain(former).for_each(|(user, password)| users.entry(user).or_default().extend(password));
    let entries = users.iter().format_with("", |(user, passwords), write| {
        let rules = match passwords.as_slice() {
            [] => Rules::disabled(),
            passwords => Rules::new(Scope::Server, &CommandOverrides::default(), passwords),
        };
        write(&format_args!("user {user} {rules}\n"))
    });
    [(USERS, entries.to_string()), (LOGIN, format!("{}\n{}\n", login.0, login.1.expose_secret()))].map(|(path, contents)| Upload {
        path: path.to_owned(),
        owner: FileOwner::Ids(999, 0),
        bytes: contents.into_bytes().into(),
        on_change: UploadChange::Keep,
        ..
    })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use recovery::{Dataset, Restoration};
