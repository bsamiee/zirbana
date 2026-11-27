#![feature(const_cmp, const_trait_impl, default_field_values, normalize_lexically)]

use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::{NESlice, NEVec};
use secrecy::{ExposeSecret as _, SecretSlice, SecretString};
use zirbana_types::{Category, Command, Generated, MIGRATOR, MOVER, Name, Ready, Stop};

// --- [TYPES] ---------------------------------------------------------------------------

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
    App,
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
    Scopes,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const RUSTFS: &str = "ghcr.io/rustfs/rustfs:1.0.6@sha256:ee717072290bec9b11abfc0365f8310b00df1cd9b3639943edae47bdef05044a";

const TRAEFIK: &str = "ghcr.io/traefik/traefik:v3.8.0@sha256:cd3078e07dfe0c551b1df6fca2697c52f35da0a18c7bd81da4d3b1f012405098";

const ZITADEL: &str = "ghcr.io/zitadel/zitadel:v4.20.6@sha256:169179455987c52d89c6c719bcd2871d6797e8a8df7c44396cd96d34eec56363";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Interface {
    pub instance: (Category, Member),
    pub limit: Option<usize> = None,
    pub dot: char = '_',
    pub endings: &'static [&'static str] = &[],
    pub properties: &'static [Property],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pin {
    Published { reference: &'static str, digest: &'static str },
    Built(Built),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    pub repositories: NESlice<'static, &'static str>,
    pub base: &'static str,
    pub epoch: u64,
    pub platforms: &'static [(&'static str, Digests)],
    pub dockerfile: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Digests<D = &'static str> {
    pub manifest: D,
    pub config: D,
}

#[derive(Debug)]
pub struct Machine<U = Unit> {
    pub units: NEVec<U>,
}

#[derive(Debug)]
pub struct Unit {
    pub name: Option<&'static str> = None,
    pub command: Command,
    pub env: BTreeMap<&'static str, SecretString> = BTreeMap::new(),
    pub user: Option<&'static str> = None,
    pub port: NonZero<u16>,
    pub volume: Option<&'static str> = None,
    pub ready: Ready,
    pub stop: Stop,
    pub uploads: Vec<Upload> = Vec::new(),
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

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        | Property::App
        | Property::Tls
        | Property::From
        | Property::Issuer
        | Property::DiscoveryUrl
        | Property::JwksUrl
        | Property::Audience
        | Property::ClientId
        | Property::Callback
        | Property::Scopes => false,
    }
}

#[must_use]
pub const fn interface(category: Category) -> Interface {
    use Property::{
        AccessKeyId, App, Audience, Bucket, Database, DiscoveryUrl, Endpoint, From, Host, Issuer, JwksUrl, Name, Password, PoolUrl, Port, Prefix, ReadUrl, Region, Retention, SecretAccessKey, Store,
        Tls, Url, User,
    };
    const DATABASE: &[Property] = &[Host, Port, User, Password, Database, Url, PoolUrl, ReadUrl, Tls];
    const BUCKET: &[Property] = &[Endpoint, Region, Bucket, AccessKeyId, SecretAccessKey, Tls];
    const CACHE: &[Property] = &[Host, Port, User, Password, Prefix, Url, Tls];
    let relational = (Category::RelationalDatabase, Member::Postgres);
    match category {
        Category::RelationalDatabase => Interface { instance: relational, limit: Some(MAX_IDENTIFIER_LENGTH - MIGRATOR.len().max(MOVER.len())), properties: DATABASE, .. },
        Category::ObjectStorage => Interface { instance: (category, Member::Seaweedfs), limit: Some(63), dot: '-', endings: &["-s3alias"], properties: BUCKET },
        Category::Cache | Category::KeyValue => Interface { instance: (category, Member::Valkey), properties: CACHE, .. },
        Category::Queue => Interface { instance: relational, properties: &[Store, Url, Name, Tls], .. },
        Category::Stream => Interface { instance: relational, properties: &[Store, Url, Name, Retention, App, Tls], .. },
        Category::Mail => Interface { instance: relational, properties: &[Store, Url, Name, From, Tls], .. },
        Category::Identity => Interface { instance: (category, Member::Zitadel), properties: &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls], .. },
        Category::ReverseProxy => Interface { instance: (category, Member::Traefik), properties: &[], .. },
    }
}

#[must_use]
pub const fn ports(member: Member) -> &'static [NonZero<u16>] {
    match member {
        Member::Postgres => &postgres::PORTS,
        Member::Valkey => &[valkey::PORT],
        Member::Seaweedfs => &[seaweedfs::PORT],
        Member::Rustfs => const { &[NonZero::new(9000).unwrap()] },
        Member::Traefik => const { &[NonZero::new(80).unwrap(), NonZero::new(443).unwrap()] },
        Member::Zitadel => const { &[NonZero::new(8080).unwrap()] },
    }
}

#[must_use]
pub const fn digest(reference: &str) -> Option<&str> {
    let mut rest = reference.as_bytes();
    while let [byte, after @ ..] = rest
        && *byte != b'@'
    {
        rest = after;
    }
    match rest {
        [_, digest @ ..] => Some(reference.split_at(reference.len() - digest.len()).1),
        [] => None,
    }
}

#[must_use]
pub const fn pin(member: Member) -> Pin {
    const fn published(reference: &'static str) -> Option<Pin> {
        match digest(reference) {
            Some(digest) => Some(Pin::Published { reference, digest }),
            None => None,
        }
    }
    match member {
        Member::Postgres => Pin::Built(postgres::BUILT),
        Member::Valkey => const { published(valkey::PIN).unwrap() },
        Member::Seaweedfs => const { published(seaweedfs::PIN).unwrap() },
        Member::Rustfs => const { published(RUSTFS).unwrap() },
        Member::Traefik => const { published(TRAEFIK).unwrap() },
        Member::Zitadel => const { published(ZITADEL).unwrap() },
    }
}

#[must_use]
pub const fn major(member: Member) -> NonZero<u16> {
    const fn tagged(reference: &str) -> Option<NonZero<u16>> {
        let (mut rest, mut major, mut leading) = (reference.as_bytes(), 0_u16, false);
        while let [byte, after @ ..] = rest
            && *byte != b'@'
        {
            (major, leading) = match (*byte, leading) {
                (b':', _) => (0, true),
                (b'v', true) if major == 0 => (0, true),
                (b'0'..=b'9', true) => (major * 10 + (*byte - b'0') as u16, true),
                (b'/', _) => (0, false),
                _ => (major, false),
            };
            rest = after;
        }
        NonZero::new(major)
    }
    match member {
        Member::Postgres => const { tagged(postgres::BUILT.repositories.first()).unwrap() },
        Member::Valkey => const { tagged(valkey::PIN).unwrap() },
        Member::Seaweedfs => const { tagged(seaweedfs::PIN).unwrap() },
        Member::Rustfs => const { tagged(RUSTFS).unwrap() },
        Member::Traefik => const { tagged(TRAEFIK).unwrap() },
        Member::Zitadel => const { tagged(ZITADEL).unwrap() },
    }
}

const FORMS: [(Category, Member, &[Generated], fn(&Name, &BTreeMap<Generated, SecretString>) -> Option<Machine>); 4] = [
    (Category::RelationalDatabase, Member::Postgres, &[Generated::Password], postgres::machine),
    (Category::Cache, Member::Valkey, &[Generated::Password], valkey::cache),
    (Category::KeyValue, Member::Valkey, &[Generated::Password], valkey::key_value),
    (Category::ObjectStorage, Member::Seaweedfs, &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey], seaweedfs::machine),
];

#[must_use]
pub fn instance(category: Category, member: Member) -> String {
    match FORMS.iter().filter(|(_, by, ..)| *by == member).count() {
        0 | 1 => member.to_string(),
        _ => format!("{member}-{category}"),
    }
}

#[must_use]
pub fn secrets(category: Category, member: Member) -> Option<&'static [Generated]> { FORMS.iter().find(|(served, by, ..)| (*served, *by) == (category, member)).map(|(_, _, secrets, _)| *secrets) }

#[must_use]
pub fn machine(category: Category, member: Member, instance: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    FORMS.iter().find(|(served, by, ..)| (*served, *by) == (category, member)).and_then(|(.., form)| form(instance, secrets))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod bases;
mod postgres;
mod seaweedfs;
mod valkey;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use bases::{
    Base, Build, Closure, ClosureError, Crate, Dockerfile, Dotnet, Evaluation, Files, Images, Package, REPO, Roll, SOURCE, SOURCE_DATE_EPOCH, closure, dockerfile, folder, reading, rebuild,
};
pub use postgres::{EXTENSIONS, MAX_IDENTIFIER_LENGTH, Postgres, Structure, WORK, WORK_VERSION, creatable};
pub use seaweedfs::REGION;
