use core::net::Ipv4Addr;
use core::num::NonZero;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, PortBinding};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, ImageReference, Project};

use crate::access_control::password_hash;
use crate::connection::ADMINISTRATOR;

// --- [VALUES] --------------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(6379).unwrap();
pub const DATA: &str = "/data";
pub const SNAPSHOT: &str = "/data/snapshot.rdb";

const USERS: &str = "/tmp/users.acl";
const ACCOUNT: u32 = 999;
const START: &str = r#"cd "$1"
[ -e users.acl ] || { cp -p "$2" users.acl.initial && mv users.acl.initial users.acl; }
[ ! -e snapshot.rdb ] || [ -e appendonlydir ] || {
    mkdir -p restored && ln -f snapshot.rdb restored/appendonly.aof.1.base.rdb
    echo 'file appendonly.aof.1.base.rdb seq 1 type b' > restored/appendonly.aof.manifest
    chown -R 999 restored && mv restored appendonlydir && rm snapshot.rdb
}
shift 2; exec docker-entrypoint.sh "$@""#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Engine {
    Valkey,
    Redis,
}

impl Engine {
    pub const PASSWORD_VARIABLE: &str = "REDISCLI_AUTH";

    #[must_use]
    pub fn ready(self) -> NEVec<String> { NEVec::from((format!("{self}-cli"), ["-e", "ping"].map(str::to_owned).into())) }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerConfig<'_> {
    #[must_use]
    pub fn command(&self) -> NEVec<String> {
        let storage: &[(&str, &str)] = match self.storage {
            Storage::Cache => &[("maxmemory-policy", "allkeys-lru"), ("appendonly", "no")],
            Storage::Durable => &[("maxmemory-policy", "noeviction"), ("appendonly", "yes"), ("appendfsync", "everysec")],
        };
        let fixed = [("aclfile", "/data/users.acl"), ("dir", DATA), ("save", ""), ("databases", "1"), ("repl-diskless-sync-delay", "0")];
        let settings = fixed.iter().chain(storage).map(|&(setting, value)| (setting, value.to_owned())).chain(self.max_memory.map(|limit| ("maxmemory", limit.to_string())));
        let shell = ["-ec", START, "sh", DATA, USERS].map(str::to_owned).into_iter().chain([format!("{}-server", self.engine)]);
        NEVec::from(("sh".to_owned(), shell.chain(settings.flat_map(|(setting, value)| [format!("--{setting}"), value])).collect()))
    }

    #[must_use]
    pub fn users(&self) -> Upload {
        let administrator = format!("user {ADMINISTRATOR} on #{} ~* &* +@all\n", password_hash(self.administrator));
        Upload { path: USERS.to_owned(), uid: ACCOUNT, gid: ACCOUNT, bytes: administrator.into_bytes().into(), .. }
    }

    #[must_use]
    pub fn container(&self, project: &Project, name: &str, image: ImageReference, published: NonZero<u16>) -> ContainerSpec {
        let unit = project.container_name(name);
        let binding = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: Some(published.to_string()) };
        let volume = (self.storage == Storage::Durable).then(|| Mount { target: Some(DATA.to_owned()), source: Some(unit.clone()), typ: Some(MountType::VOLUME), ..Mount::default() });
        let host = HostConfig { init: Some(true), port_bindings: Some([(format!("{PORT}/tcp"), Some(vec![binding]))].into()), mounts: Some(volume.into_iter().collect()), ..HostConfig::default() };
        let env = vec![format!("{}={}", Engine::PASSWORD_VARIABLE, self.administrator.expose_secret())];
        let body = ContainerCreateBody { cmd: Some(self.command().into()), env: Some(env), host_config: Some(host), ..ContainerCreateBody::default() };
        let probe = Probe { check: Some(Check::Command(self.engine.ready())), .. };
        ContainerSpec { project: project.clone(), identity: name.to_owned(), name: unit, image, body, probe, uploads: vec![self.users()], .. }
    }
}
