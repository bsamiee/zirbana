#![feature(control_flow_into_value, default_field_values, normalize_lexically)]

use core::num::{NonZero, ParseIntError};
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret as _, SecretSlice, SecretString};
use zirbana_types::{Command, Generated, Name, Ready};

mod bases;
mod cache;
mod key_value;
mod object_storage;
mod relational_database;
mod valkey;

pub use bases::{Base, Build, Closure, ClosureError, Crate, Dotnet, Evaluation, Files, Images, Package, Roll, bases, closure, dockerfile, rebuild};
pub use relational_database::postgres::{Postgres, Structure, WORK, WORK_VERSION};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum Category {
    RelationalDatabase,
    ObjectStorage,
    Cache,
    KeyValue,
    Queue,
    Stream,
    Identity,
    Mail,
    ReverseProxy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Member {
    Postgres,
    Valkey,
    Seaweedfs,
    Rustfs,
    Traefik,
    Zitadel,
}

#[derive(Debug)]
pub struct Interface {
    pub instance: (Category, Member),
    pub limit: Option<usize>,
    pub dot: char,
    pub endings: &'static [&'static str],
    pub properties: &'static [Property],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Property {
    Host,
    Port,
    User,
    Password,
    Database,
    Url,
    PoolUrl,
    Endpoint,
    Region,
    Bucket,
    AccessKeyId,
    SecretAccessKey,
    Prefix,
    Store,
    Name,
    Retention,
    ReadUrl,
    Tls,
    From,
    Issuer,
    DiscoveryUrl,
    JwksUrl,
    Audience,
    ClientId,
    ClientSecret,
    Callback,
}

#[must_use]
pub const fn secret(property: Property) -> bool {
    match property {
        Property::Password | Property::Url | Property::PoolUrl | Property::ReadUrl | Property::SecretAccessKey | Property::ClientSecret => true,
        Property::Host
        | Property::Port
        | Property::User
        | Property::Database
        | Property::Endpoint
        | Property::Region
        | Property::Bucket
        | Property::AccessKeyId
        | Property::Prefix
        | Property::Store
        | Property::Name
        | Property::Retention
        | Property::Tls
        | Property::From
        | Property::Issuer
        | Property::DiscoveryUrl
        | Property::JwksUrl
        | Property::Audience
        | Property::ClientId
        | Property::Callback => false,
    }
}

#[must_use]
pub const fn interface(category: Category) -> Interface {
    use Property::{
        AccessKeyId, Audience, Bucket, Database, DiscoveryUrl, Endpoint, From, Host, Issuer, JwksUrl, Name, Password, PoolUrl, Port, Prefix, ReadUrl, Region, Retention, SecretAccessKey, Store, Tls,
        Url, User,
    };
    const DATABASE: &[Property] = &[Host, Port, User, Password, Database, Url, PoolUrl, ReadUrl, Tls];
    const BUCKET: &[Property] = &[Endpoint, Region, Bucket, AccessKeyId, SecretAccessKey, Tls];
    const CACHE: &[Property] = &[Host, Port, User, Password, Prefix, Url, Tls];
    const QUEUE: &[Property] = &[Store, Url, Name, Tls];
    const STREAM: &[Property] = &[Store, Url, Name, Retention, Tls];
    const MAIL: &[Property] = &[Store, Url, Name, From, Tls];
    const IDENTITY: &[Property] = &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls];
    let postgres = (Category::RelationalDatabase, Member::Postgres);
    let (instance, limit, properties): (_, _, &[Property]) = match category {
        Category::RelationalDatabase => (postgres, Some(MAX_IDENTIFIER_LENGTH - "_owner".len()), DATABASE),
        Category::ObjectStorage => ((category, Member::Seaweedfs), Some(63), BUCKET),
        Category::Cache | Category::KeyValue => ((category, Member::Valkey), None, CACHE),
        Category::Queue => (postgres, None, QUEUE),
        Category::Stream => (postgres, None, STREAM),
        Category::Mail => (postgres, None, MAIL),
        Category::Identity => ((category, Member::Zitadel), None, IDENTITY),
        Category::ReverseProxy => ((category, Member::Traefik), None, &[]),
    };
    let (dot, endings): (_, &[&str]) = match category {
        Category::ObjectStorage => ('-', &["-s3alias"]),
        Category::RelationalDatabase | Category::Cache | Category::KeyValue | Category::Queue | Category::Stream | Category::Identity | Category::Mail | Category::ReverseProxy => ('_', &[]),
    };
    Interface { instance, limit, dot, endings, properties }
}

#[must_use]
pub const fn ports(member: Member) -> &'static [NonZero<u16>] {
    match member {
        Member::Postgres => &relational_database::postgres::PORTS,
        Member::Valkey => &[valkey::PORT],
        Member::Seaweedfs => &[object_storage::seaweedfs::S3],
        Member::Rustfs => const { &[NonZero::new(9000).unwrap()] },
        Member::Traefik => const { &[NonZero::new(80).unwrap(), NonZero::new(443).unwrap()] },
        Member::Zitadel => const { &[NonZero::new(8080).unwrap()] },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pin {
    Published(&'static str),
    Built(Built),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Built {
    #[serde(borrow)]
    pub repositories: NEVec<&'static str>,
    pub base: &'static str,
    pub epoch: u64,
    #[serde(borrow)]
    pub platforms: BTreeMap<&'static str, Digests>,
    #[serde(skip, default = "postgres_dockerfile")]
    pub dockerfile: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Digests<D = &'static str> {
    pub manifest: D,
    pub config: D,
}

const fn postgres_dockerfile() -> &'static str { include_str!("postgres.Dockerfile") }

pub fn pin(member: Member) -> Result<Pin, serde_path_to_error::Error<serde_json::Error>> {
    match member {
        Member::Postgres => serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(include_str!("postgres.pin"))).map(Pin::Built),
        Member::Valkey => Ok(Pin::Published(include_str!("valkey.pin").trim_ascii_end())),
        Member::Seaweedfs => Ok(Pin::Published(include_str!("seaweedfs.pin").trim_ascii_end())),
        Member::Rustfs => Ok(Pin::Published(include_str!("rustfs.pin").trim_ascii_end())),
        Member::Traefik => Ok(Pin::Published(include_str!("traefik.pin").trim_ascii_end())),
        Member::Zitadel => Ok(Pin::Published(include_str!("zitadel.pin").trim_ascii_end())),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MajorError {
    #[error(transparent)]
    Pin(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Tag(#[from] ParseIntError),
}

pub fn major(member: Member) -> Result<NonZero<u16>, MajorError> {
    let pinned = pin(member)?;
    let reference = match &pinned {
        Pin::Published(reference) => reference.split_once('@').map_or(*reference, |(reference, _)| reference),
        Pin::Built(Built { repositories, base: _, epoch: _, platforms: _, dockerfile: _ }) => repositories.first(),
    };
    let tag = reference.rsplit_once(':').map_or(reference, |(_, tag)| tag.strip_prefix('v').unwrap_or(tag));
    Ok(tag.split_once('.').map_or(tag, |(major, _)| major).parse()?)
}

#[must_use]
pub fn creatable(name: &str) -> bool { include_str!("postgres.extensions").lines().any(|listed| listed == name) }

pub const MAX_IDENTIFIER_LENGTH: usize = 63;

#[derive(Debug)]
pub struct Machine<S = Server> {
    pub server: S,
    pub pooler: Option<S>,
}

#[derive(Debug)]
pub struct Server {
    pub command: Command,
    pub env: BTreeMap<&'static str, SecretString>,
    pub user: Option<&'static str>,
    pub port: NonZero<u16>,
    pub volume: Option<&'static str>,
    pub ready: Ready,
    pub uploads: Vec<Upload>,
}

#[derive(Debug, Clone)]
pub struct Upload {
    pub path: &'static str,
    pub uid: u32,
    pub gid: u32,
    pub bytes: SecretSlice<u8>,
}

impl PartialEq for Upload {
    fn eq(&self, other: &Self) -> bool {
        let Self { path, uid, gid, bytes } = self;
        (*path, *uid, *gid, bytes.expose_secret()) == (other.path, other.uid, other.gid, other.bytes.expose_secret())
    }
}

#[must_use]
pub fn instance(category: Category, member: Member) -> String {
    match FORMS.iter().filter(|(_, by, ..)| *by == member).count() {
        0 | 1 => member.to_string(),
        _ => format!("{member}-{category}"),
    }
}

const FORMS: [(Category, Member, &[Generated], fn(&Name, &BTreeMap<Generated, SecretString>) -> Option<Machine>); 4] = [
    (Category::RelationalDatabase, Member::Postgres, &[Generated::Password], relational_database::postgres::machine),
    (Category::Cache, Member::Valkey, &[Generated::Password], cache::valkey::machine),
    (Category::KeyValue, Member::Valkey, &[Generated::Password], key_value::valkey::machine),
    (Category::ObjectStorage, Member::Seaweedfs, &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey], object_storage::seaweedfs::machine),
];

#[must_use]
pub fn secrets(category: Category, member: Member) -> Option<&'static [Generated]> { FORMS.iter().find(|(served, by, ..)| (*served, *by) == (category, member)).map(|(_, _, secrets, _)| *secrets) }

#[must_use]
pub fn machine(category: Category, member: Member, instance: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    FORMS.iter().find(|(served, by, ..)| (*served, *by) == (category, member)).and_then(|(.., form)| form(instance, secrets))
}
