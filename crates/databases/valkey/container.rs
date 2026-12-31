use core::net::{IpAddr, Ipv4Addr};
use core::{iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator, iter::once, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::Reload;
use zirbana_docker::containers::files::{FileOwner, FileUpdate, Upload, UploadChange};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, DockerError, Project, ProjectClient};
use zirbana_registry::PinnedImage;

use crate::acl::CommandOverrides;
use crate::{ADMINISTRATOR, Changes, Endpoint, Engine, Grant, Login, PORT, Scope, Server, ServerSample, Snapshot, TLS_PORT, ValkeyError};

// --- [MODULES] -------------------------------------------------------------------------

mod recovery;

// --- [VALUES] --------------------------------------------------------------------------

pub const DATA: &str = "/data";

const CERTIFICATE: &str = "/tmp/server.pem";
const LOGIN: &str = "/tmp/administrator";
const NO_EVICTION: &str = "noeviction";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONFIGURATION]

impl Engine {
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

    fn administration(self, login: Login<'_>, users: &BTreeMap<&str, Option<Grant<'_>>>) -> Upload {
        let (users, overrides) = (iter::chain([(&ADMINISTRATOR, &None)], users).collect::<BTreeMap<_, _>>(), CommandOverrides::default());
        let entries = users.into_iter().format_with("", |(user, grant), entry| entry(&format_args!("user {user} {}\n", overrides.rules(grant.as_ref()))));
        self.file(LOGIN, format!("{}\n{}\n{entries}", login.user, login.password.expose_secret()), UploadChange::Keep)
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
        let (appends, policy) = match self.storage {
            Storage::Cache => ("no", "allkeys-lru"),
            Storage::Durable { .. } => ("yes", NO_EVICTION),
            Storage::Memory => ("no", NO_EVICTION),
        };
        let (users, program) = (format!("{DATA}/{}.acl", self.engine), format!("{}-server", self.engine));
        let [limit, port, tls_port] = [self.max_memory.map_or(0, NonZero::get), PORT.get().into(), TLS_PORT.get().into()].map(|number| number.to_string());
        let options = [
            ("aclfile", users.as_str()),
            ("appenddirname", "appendonlydir"),
            ("appendfilename", "appendonly.aof"),
            ("appendonly", appends),
            ("bind", "* -::*"),
            ("daemonize", "no"),
            ("databases", "1"),
            ("dbfilename", "dump.rdb"),
            ("dir", DATA),
            ("maxmemory", &limit),
            ("maxmemory-policy", policy),
            ("port", &port),
            ("repl-diskless-sync", "yes"),
            ("repl-diskless-sync-delay", "0"),
            ("save", ""),
            ("shutdown-timeout", "0"),
        ];
        let secured = [("tls-auth-clients", "no"), ("tls-cert-file", CERTIFICATE), ("tls-key-file", CERTIFICATE), ("tls-port", &tls_port)];
        let options = chain!(options, self.certificate.into_iter().flat_map(|_| secured)).collect::<Vec<_>>();
        let taken = self.settings.keys().find(|name| options.iter().any(|(option, _)| option.eq_ignore_ascii_case(name)));
        taken.map_or(Ok(()), |name| Err(ValkeyError::Configured { name: name.clone() }))?;
        let stated = chain!(options, self.settings.iter().map(|(option, value)| (option.as_str(), value.as_str())));
        let shell = once("sh").chain(["-ec", include_str!("container/start.sh"), "sh", DATA, LOGIN, appends, &users, &program]).map(str::to_owned);
        Ok(shell.chain(stated.flat_map(|(option, value)| [format!("--{option}"), value.to_owned()])).collect())
    }

    fn uploads(&self) -> Vec<Upload> {
        let certificate = self.certificate.map(|Certificate { chain, key }| self.engine.file(CERTIFICATE, format!("{}\n{chain}", key.expose_secret()), UploadChange::Reload));
        let administration = self.engine.administration(self.administrator, &administrators(iter::chain([self.administrator], self.former_administrator)));
        iter::once(administration).chain(certificate).collect()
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
    pub docker: &'server ProjectClient,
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

    async fn reconcile(&self, login: Login<'_>, timeout: Duration, changes: &Changes<'_>) -> Result<(), ValkeyError> {
        self.connected(login, timeout, async |server| server.reconcile(changes).await).await
    }

    pub async fn issue(&self, administrator: Login<'_>, login: Login<'_>, scope: Scope<'_>, timeout: Duration) -> Result<(), ValkeyError> {
        let grant = Grant { scope, passwords: nev![login.password] };
        self.reconcile(administrator, timeout, &Changes { users: [(login.user, Some(grant))].into(), .. }).await?;
        self.sign_in(login, timeout).await
    }

    async fn sign_in(&self, login: Login<'_>, timeout: Duration) -> Result<(), ValkeyError> { self.connected(login, timeout, async |_| Ok(())).await }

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
        let info = self.docker.commands(self.name).exec(self.engine.administrative(&["-e", "--raw", "INFO", "ALL"])).await?;
        Ok(ServerSample::from_info(&String::from_utf8_lossy(&info), Timestamp::now()))
    }

    async fn wait_ready(&self) -> Result<(), DockerError> {
        let polling = ["sh", "-c", "until \"$@\" >/dev/null 2>&1; do sleep 0.05; done", "sh"].map(str::to_owned).into_iter().chain(self.engine.ready());
        self.docker.commands(self.name).within(Duration::MAX).exec(polling).await.map(drop)
    }

    // --- [ADMINISTRATORS]

    pub async fn administrator(&self) -> Result<Option<(String, SecretString)>, ValkeyError> {
        let login = self.docker.read_file(self.name, LOGIN).await?;
        Ok(login.as_deref().and_then(|file| {
            let mut lines = str::from_utf8(file).ok()?.lines();
            Some((lines.next()?.to_owned(), lines.next()?.into()))
        }))
    }

    pub async fn issue_administrator(&self, former: Login<'_>, next: Login<'_>, timeout: Duration) -> Result<(), ValkeyError> {
        let changes = Changes { users: administrators([next, former]), .. };
        self.reconcile(former, timeout, &changes).await?;
        self.sign_in(next, timeout).await?;
        self.record_administrators(next, &changes).await
    }

    pub async fn retire_administrator(&self, active: Login<'_>, former: &str, timeout: Duration) -> Result<(), ValkeyError> {
        let changes = Changes { users: iter::chain([(former, None), (ADMINISTRATOR, None)], administrators([active])).collect(), .. };
        self.record_administrators(active, &changes).await?;
        self.reconcile(active, timeout, &changes).await
    }

    async fn record_administrators(&self, login: Login<'_>, changes: &Changes<'_>) -> Result<(), ValkeyError> {
        let update = FileUpdate { uploads: vec![self.engine.administration(login, &changes.users)], .. };
        Ok(self.docker.update_files(self.name, &update).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn administrators<'login>(logins: impl IntoIterator<Item = Login<'login>>) -> BTreeMap<&'login str, Option<Grant<'login>>> {
    let passwords = logins.into_iter().map(|Login { user, password }| (user, password)).into_group_map().into_iter();
    passwords.map(|(user, passwords)| (user, NEVec::try_from_vec(passwords).map(|passwords| Grant { scope: Scope::Server, passwords }))).collect()
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use recovery::{Capacity, Dataset, Refusal, Rehearsal, Restoration};
