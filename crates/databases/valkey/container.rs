use core::net::{IpAddr, Ipv4Addr};
use core::{iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator, iter::once, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::Reload;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::{exec::Limits, files::FileOwner, files::FileUpdate, files::Upload, files::UploadChange};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Namespace, Project};
use zirbana_registry::PinnedImage;

use crate::acl::{CommandOverrides, DISABLED};
use crate::{ADMINISTRATOR, Changes, Endpoint, Engine, Grant, Login, PORT, Scope, Server, ServerSample, Snapshot, TLS_PORT, ValkeyError};

// --- [MODULES] -------------------------------------------------------------------------

mod recovery;

// --- [VALUES] --------------------------------------------------------------------------

pub const DATA: &str = "/data";

const CERTIFICATE: &str = "/tmp/server.pem";
const LOGIN: &str = "/tmp/administrator";
const NO_EVICTION: &str = "noeviction";
const UNLIMITED: Limits = Limits { within: Duration::MAX, .. };
const USERS: &str = "/tmp/users.acl";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONFIGURATION]

impl Engine {
    #[must_use]
    pub fn ready(self) -> NEVec<String> { self.administrative(&["-e", "ping"]) }

    fn reload(self) -> NEVec<String> { self.administrative(&["-e", "CONFIG", "SET", "tls-cert-file", CERTIFICATE, "tls-key-file", CERTIFICATE]) }

    fn administrative(self, arguments: &[&str]) -> NEVec<String> {
        const SIGN_IN: &str = r#"{ IFS= read -r user && IFS= read -r REDISCLI_AUTH; } < "$1"
export REDISCLI_AUTH
client=$2
shift 2
exec "$client" --user "$user" "$@""#;
        once("sh".to_owned()).chain(["-ec", SIGN_IN, "sh", LOGIN].map(str::to_owned)).chain([format!("{self}-cli")]).chain(arguments.iter().copied().map(str::to_owned)).collect()
    }

    fn administration(self, login: Login<'_>, former: Option<(&str, Option<&SecretString>)>) -> [Upload; 2] {
        let seeds = iter::once((login.user, Some(login.password))).chain(former).chain([(ADMINISTRATOR, None)]).sorted_by_key(|(user, _)| *user).collect::<Vec<_>>();
        let entries = seeds.chunk_by(|(user, _), (other, _)| user == other).filter_map(|rows| {
            let passwords = NEVec::try_from_vec(rows.iter().filter_map(|(_, password)| *password).collect());
            let rules = passwords.map_or_else(|| DISABLED.to_owned(), |passwords| Grant { scope: Scope::Server, passwords }.rules(&CommandOverrides::default()));
            Some(format!("user {} {rules}\n", rows.first()?.0))
        });
        [self.file(USERS, entries.collect(), UploadChange::Keep), self.file(LOGIN, format!("{}\n{}\n", login.user, login.password.expose_secret()), UploadChange::Keep)]
    }

    fn file(self, path: &str, contents: String, on_change: UploadChange) -> Upload {
        Upload { path: path.to_owned(), owner: FileOwner::Named { user: self.to_string(), group: None }, bytes: contents.into_bytes().into(), on_change, .. }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    Cache,
    Durable { volume: Option<String> },
    Memory,
}

#[derive(Debug, Clone, Copy)]
pub struct Certificate<'pem> {
    pub chain: &'pem str,
    pub key: &'pem SecretString,
}

#[derive(Debug, Clone)]
pub struct ServerConfig<'login> {
    pub engine: Engine,
    pub storage: Storage,
    pub max_memory: Option<NonZero<u64>> = None,
    pub administrator: Login<'login>,
    pub former_administrator: Option<Login<'login>> = None,
    pub certificate: Option<Certificate<'login>> = None,
    pub settings: BTreeMap<String, String> = BTreeMap::new(),
}

impl ServerConfig<'_> {
    fn command(&self) -> Result<NEVec<String>, ValkeyError> {
        let configured = self.options().collect::<Vec<_>>();
        let taken = self.settings.keys().find(|name| configured.iter().any(|(option, _)| option.eq_ignore_ascii_case(name)));
        taken.map_or(Ok(()), |name| Err(ValkeyError::Configured { name: name.clone() }))?;
        let disposable = if self.storage == Storage::Cache { self.snapshot() } else { "" };
        let shell = once("sh").chain(["-ec", include_str!("container/start.sh"), "sh", DATA, USERS, disposable]).map(str::to_owned);
        let server = shell.chain([self.users(), format!("{}-server", self.engine)]);
        let configured = configured.into_iter().map(|(option, value)| [format!("--{option}"), value]);
        Ok(server.chain(configured.flatten()).chain(self.settings.iter().flat_map(|(option, value)| [format!("--{option}"), value.clone()])).collect())
    }

    fn options(&self) -> impl Iterator<Item = (&'static str, String)> {
        let (appends, policy) = match self.storage {
            Storage::Cache => ("no", "allkeys-lru"),
            Storage::Durable { .. } => ("yes", NO_EVICTION),
            Storage::Memory => ("no", NO_EVICTION),
        };
        let fixed = [
            ("appenddirname", "appendonlydir"),
            ("appendfilename", "appendonly.aof"),
            ("appendonly", appends),
            ("bind", "* -::*"),
            ("daemonize", "no"),
            ("databases", "1"),
            ("dbfilename", self.snapshot()),
            ("dir", DATA),
            ("maxmemory-policy", policy),
            ("repl-diskless-sync", "yes"),
            ("repl-diskless-sync-delay", "0"),
            ("save", ""),
            ("shutdown-timeout", "0"),
        ];
        let secured = self.certificate.map(|_| [("tls-auth-clients", "no"), ("tls-cert-file", CERTIFICATE), ("tls-key-file", CERTIFICATE)]);
        let ports = iter::once(("port", PORT)).chain(self.certificate.map(|_| ("tls-port", TLS_PORT)));
        let computed = [("aclfile", self.users()), ("maxmemory", self.max_memory.map_or(0, NonZero::get).to_string())];
        let written = fixed.into_iter().chain(secured.into_iter().flatten()).map(|(option, value)| (option, value.to_owned()));
        written.chain(computed).chain(ports.map(|(option, port)| (option, port.to_string())))
    }

    const fn snapshot(&self) -> &'static str {
        match self.storage {
            Storage::Cache => "cache.rdb",
            Storage::Durable { .. } | Storage::Memory => "dump.rdb",
        }
    }

    fn users(&self) -> String { format!("{DATA}/{}.acl", self.engine) }

    fn uploads(&self) -> Vec<Upload> {
        let certificate = self.certificate.map(|Certificate { chain, key }| self.engine.file(CERTIFICATE, format!("{}\n{chain}", key.expose_secret()), UploadChange::Reload));
        self.engine.administration(self.administrator, self.former_administrator.map(|former| (former.user, Some(former.password)))).into_iter().chain(certificate).collect()
    }

    pub fn container(&self, project: &Project, name: &str, image: PinnedImage, published: Option<NonZero<u16>>) -> Result<ContainerSpec, ValkeyError> {
        let (kind, source) = match &self.storage {
            Storage::Cache => (MountType::VOLUME, None),
            Storage::Durable { volume } => (MountType::VOLUME, volume.clone()),
            Storage::Memory => (MountType::TMPFS, None),
        };
        let data = Mount { target: Some(DATA.to_owned()), source, typ: Some(kind), ..Mount::default() };
        let host = HostConfig { init: Some(true), mounts: Some(vec![data]), ..HostConfig::default() };
        let body = ContainerCreateBody { cmd: Some(self.command()?.into()), host_config: Some(host), ..ContainerCreateBody::default() };
        let ports = iter::once((PORT, published)).chain(self.certificate.map(|_| (TLS_PORT, None))).collect::<Vec<_>>();
        let (probe, reload) = (Probe { check: Some(Check::Command(self.engine.ready())), .. }, Reload::Command(self.engine.reload()));
        Ok(ContainerSpec { probe, reload, uploads: self.uploads(), ..ContainerSpec::service(project, name, image, &ports, body) })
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
        let socket = container.and_then(|container| container.endpoint(PORT, on_loopback));
        socket.and_then(|socket| NonZero::new(socket.port())).ok_or_else(|| DockerError::missing(format!("published port {PORT} of container {}", self.name)))
    }

    pub async fn connected<T, E: From<DockerError> + From<ValkeyError>>(&self, login: Login<'_>, timeout: Duration, work: impl AsyncFnOnce(Server) -> Result<T, E>) -> Result<T, E> {
        let connecting = async |port| work(Server::connect(&Endpoint::loopback(port), login, timeout).await?).await;
        self.docker.with_loopback(self.port().await?, connecting).await
    }

    pub async fn reconcile(&self, login: Login<'_>, timeout: Duration, changes: &Changes<'_>) -> Result<(), NEVec<ValkeyError>> {
        self.connected(login, timeout, async |server| Ok::<_, ValkeyError>(server.reconcile(changes).await)).await.map_err(NEVec::new)?
    }

    pub async fn issue(&self, administrator: Login<'_>, login: Login<'_>, scope: Scope<'_>, timeout: Duration) -> Result<(), NEVec<ValkeyError>> {
        let grant = Grant { scope, passwords: nev![login.password] };
        self.reconcile(administrator, timeout, &Changes { users: [(login.user, Some(grant))].into(), .. }).await?;
        self.sign_in(login, timeout).await.map_err(NEVec::new)
    }

    pub async fn sign_in(&self, login: Login<'_>, timeout: Duration) -> Result<(), ValkeyError> { self.connected(login, timeout, async |_| Ok(())).await }

    pub async fn capture<T, E: From<DockerError> + From<ValkeyError>>(&self, login: Login<'_>, timeout: Duration, work: impl AsyncFnOnce(Dataset, Snapshot) -> Result<T, E>) -> Result<T, E> {
        let image = self.docker.image_of(self.name).await?.portable();
        let capturing = async |port| {
            let snapshot = Snapshot::take(&Endpoint::loopback(port), login, timeout).await?;
            work(Dataset { engine: self.engine, captured: snapshot.captured, image }, snapshot).await
        };
        self.docker.with_loopback(self.port().await?, capturing).await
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

    pub async fn issue_administrator(&self, former: Login<'_>, next: Login<'_>, timeout: Duration) -> Result<(), NEVec<ValkeyError>> {
        let passwords = NEVec::from((next.password, (former.user == next.user).then_some(former.password).into_iter().collect()));
        self.reconcile(former, timeout, &Changes { users: [(next.user, Some(Grant { scope: Scope::Server, passwords }))].into(), .. }).await?;
        self.sign_in(next, timeout).await.map_err(NEVec::new)?;
        self.replace_files(self.engine.administration(next, Some((former.user, Some(former.password))))).await
    }

    pub async fn retire_administrator(&self, active: Login<'_>, former: &str, timeout: Duration) -> Result<(), NEVec<ValkeyError>> {
        self.replace_files(self.engine.administration(active, Some((former, None)))).await?;
        let grant = Grant { scope: Scope::Server, passwords: nev![active.password] };
        let revoked = Some((former, None)).filter(|(former, _)| *former != active.user);
        self.reconcile(active, timeout, &Changes { users: revoked.into_iter().chain([(active.user, Some(grant))]).collect(), .. }).await
    }

    async fn replace_files(&self, uploads: [Upload; 2]) -> Result<(), NEVec<ValkeyError>> {
        let update = FileUpdate { uploads: uploads.into(), .. };
        self.docker.update_files(self.namespace, self.name, &update).await.map_err(|failure| NEVec::new(failure.into()))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use recovery::{Capacity, Dataset, Rehearsal, Restoration, Stage};
