use core::num::NonZero;

use nonempty_collections::NEVec;
use secrecy::{SecretSlice, SecretString};

use crate::access_control::password_hash;
use crate::connection::ADMINISTRATOR;

// --- [VALUES] --------------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(6379).unwrap();
pub const DATA: &str = "/data";
pub const SNAPSHOT: &str = "/data/snapshot.rdb";
pub const ACCOUNT: u32 = 999;
pub const USERS: &str = "/tmp/users.acl";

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
    #[must_use]
    pub const fn password_variable(self) -> &'static str {
        match self {
            Self::Valkey => "VALKEYCLI_AUTH",
            Self::Redis => "REDISCLI_AUTH",
        }
    }

    #[must_use]
    pub fn ready(self) -> NEVec<String> { NEVec::from((format!("{self}-cli"), ["-e", "ping"].map(str::to_owned).into())) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    Cache,
    Durable,
}

#[derive(Debug, Clone, Copy)]
pub struct Installation<'password> {
    pub engine: Engine,
    pub storage: Storage,
    pub max_memory: Option<NonZero<u64>>,
    pub administrator: &'password SecretString,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Installation<'_> {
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
    pub fn users(&self) -> SecretSlice<u8> { format!("user {ADMINISTRATOR} on #{} ~* &* +@all\n", password_hash(self.administrator)).into_bytes().into() }
}
