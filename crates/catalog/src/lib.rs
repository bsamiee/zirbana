#![feature(default_field_values, normalize_lexically)]

use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::{IntoNonEmptyIterator as _, NESlice, NEVec, NonEmptyIterator as _};
use secrecy::{ExposeSecret as _, SecretSlice, SecretString};
use zirbana_types::{Category, Command, ENGINE_ROLE_SUFFIX, Generated, Name, Ready, Stop};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display, strum::IntoStaticStr)]
#[display(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Member {
    Postgres,
    Valkey,
    Seaweedfs,
    Rustfs,
    Traefik,
    Zitadel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "kebab-case")]
#[expect(clippy::enum_variant_names, reason = "OAuth's own client types, RFC 6749 2.1, each a client whose word ends in `client`")]
pub enum Widening {
    PublicClient,
    ConfidentialClient,
}

impl Widening {
    #[must_use]
    pub const fn properties(self) -> &'static [Property] {
        match self {
            Self::PublicClient => &[Property::ClientId, Property::Callback],
            Self::ConfidentialClient => &[Property::ClientId, Property::ClientSecret, Property::Callback, Property::Scopes],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Deployed,
    Fixture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Direct,
    Proxied,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const RUSTFS: &str = "ghcr.io/rustfs/rustfs:1.0.7@sha256:69bd3c4d8d79b74723bfd68c9fbd9085155d4d4b44a5a136d87502f3075cc68c";

const ZITADEL: &str = "ghcr.io/zitadel/zitadel:v4.20.6@sha256:169179455987c52d89c6c719bcd2871d6797e8a8df7c44396cd96d34eec56363";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Interface {
    pub instance: (Category, Member),
    pub limit: Option<usize> = None,
    pub dot: char = '_',
    pub endings: &'static [&'static str] = &[],
    pub reach: Reach = Reach::Direct,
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
    pub toolchain: &'static str,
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
    pub env: BTreeMap<Generated, (&'static str, SecretString)> = BTreeMap::new(),
    pub variables: &'static [(&'static str, &'static str)] = &[],
    pub user: Option<&'static str> = None,
    pub port: NonZero<u16>,
    pub volume: Option<&'static str> = None,
    pub ready: Ready<NonZero<u16>>,
    pub stop: Stop,
    pub uploads: Vec<Upload> = Vec::new(),
}

#[derive(Debug, Clone, Copy)]
pub struct MachineForm {
    secrets: &'static [Generated],
    volume: Option<&'static str>,
    built: fn(&Name, Use, &BTreeMap<Generated, SecretString>) -> Machine,
}

impl MachineForm {
    #[must_use]
    pub const fn secrets(&self) -> &'static [Generated] { self.secrets }

    #[must_use]
    pub const fn volume(&self) -> Option<&'static str> { self.volume }

    pub fn machine(&self, instance: &Name, serving: Use, secrets: &BTreeMap<Generated, SecretString>) -> Result<Machine, NEVec<Generated>> {
        let missing = self.secrets.iter().filter(|word| !secrets.contains_key(word)).copied().collect();
        NEVec::try_from_vec(missing).map_or(Ok(()), Err)?;
        let Machine { units } = (self.built)(instance, serving, secrets);
        let held = units.into_nonempty_iter().map(|unit| match serving {
            Use::Deployed => unit,
            Use::Fixture => Unit { volume: None, ..unit },
        });
        Ok(Machine { units: held.collect() })
    }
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
        AccessKeyId, App, Audience, Bucket, Database, DiscoveryUrl, Endpoint, From, Host, Issuer, JwksUrl, Name, Password, PoolUrl, Port, Prefix, ReadUrl, Region, SecretAccessKey, Store, Tls, Url,
        User,
    };
    const DATABASE: &[Property] = &[Host, Port, User, Password, Database, Url, PoolUrl, ReadUrl, Tls];
    const BUCKET: &[Property] = &[Endpoint, Region, Bucket, AccessKeyId, SecretAccessKey, Tls];
    const CACHE: &[Property] = &[Host, Port, User, Password, Prefix, Url, Tls];
    let relational = (Category::RelationalDatabase, Member::Postgres);
    match category {
        Category::RelationalDatabase => Interface { instance: relational, limit: Some(MAX_IDENTIFIER_LENGTH - ENGINE_ROLE_SUFFIX), properties: DATABASE, .. },
        Category::ObjectStorage => Interface { instance: (category, Member::Seaweedfs), limit: Some(63), dot: '-', endings: &["-s3alias"], reach: Reach::Proxied, properties: BUCKET },
        Category::Cache | Category::KeyValue => Interface { instance: (category, Member::Valkey), properties: CACHE, .. },
        Category::Queue => Interface { instance: relational, properties: &[Store, Url, Name, Tls], .. },
        Category::Stream => Interface { instance: relational, properties: &[Store, Url, Name, App, Tls], .. },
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
        Member::Traefik => &[],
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
        Member::Traefik => const { published(traefik::PIN).unwrap() },
        Member::Zitadel => const { published(ZITADEL).unwrap() },
    }
}

#[must_use]
pub const fn major(member: Member) -> NonZero<u16> {
    const fn majored(reference: &str) -> Option<NonZero<u16>> {
        let [major, _, _] = tagged(reference);
        NonZero::new(major)
    }
    match member {
        Member::Postgres => const { majored(postgres::BUILT.repositories.first()).unwrap() },
        Member::Valkey => const { majored(valkey::PIN).unwrap() },
        Member::Seaweedfs => const { majored(seaweedfs::PIN).unwrap() },
        Member::Rustfs => const { majored(RUSTFS).unwrap() },
        Member::Traefik => const { majored(traefik::PIN).unwrap() },
        Member::Zitadel => const { majored(ZITADEL).unwrap() },
    }
}

pub(crate) const fn tagged(reference: &str) -> [u16; 3] {
    let (mut rest, mut version, mut part) = (reference.as_bytes(), [0_u16; 3], None);
    while let [byte, after @ ..] = rest
        && *byte != b'@'
    {
        let digit = (*byte).wrapping_sub(b'0') as u16;
        (version, part) = match (*byte, part, version) {
            (b':', _, _) => ([0; 3], Some(0)),
            (b'v', Some(0), [0, 0, 0]) => (version, Some(0)),
            (b'0'..=b'9', Some(0), [major, minor, patch]) => ([major * 10 + digit, minor, patch], part),
            (b'0'..=b'9', Some(1), [major, minor, patch]) => ([major, minor * 10 + digit, patch], part),
            (b'0'..=b'9', Some(2), [major, minor, patch]) => ([major, minor, patch * 10 + digit], part),
            (b'.', Some(0), _) => (version, Some(1)),
            (b'.', Some(1), _) => (version, Some(2)),
            (b'/', _, _) => ([0; 3], None),
            _ => (version, None),
        };
        rest = after;
    }
    version
}

#[must_use]
#[expect(clippy::expect_used, reason = "`main` and each category's kebab-case word are lowercase words joined by one `-`, all `Name` admits")]
pub fn instance(category: Category) -> Name {
    let word = match category {
        Category::RelationalDatabase => "main".to_owned(),
        Category::ObjectStorage | Category::Cache | Category::KeyValue | Category::Queue | Category::Stream | Category::Identity | Category::Mail | Category::ReverseProxy => category.to_string(),
    };
    Name::try_new(word).expect("a category's word")
}

#[must_use]
pub const fn form(category: Category, member: Member) -> Option<MachineForm> {
    use Category::{Cache, Identity, KeyValue, Mail, ObjectStorage, Queue, RelationalDatabase, ReverseProxy, Stream};
    use Member::{Postgres, Rustfs, Seaweedfs, Traefik, Valkey, Zitadel};
    match (category, member) {
        (RelationalDatabase, Postgres) => Some(MachineForm { secrets: postgres::SECRETS, volume: Some(postgres::VOLUME), built: postgres::machine }),
        (Cache, Valkey) => Some(MachineForm { secrets: valkey::SECRETS, volume: Some(valkey::VOLUME), built: valkey::cache }),
        (KeyValue, Valkey) => Some(MachineForm { secrets: valkey::SECRETS, volume: Some(valkey::VOLUME), built: valkey::key_value }),
        (ObjectStorage, Seaweedfs) => Some(MachineForm { secrets: seaweedfs::SECRETS, volume: Some(seaweedfs::VOLUME), built: seaweedfs::machine }),
        (ReverseProxy, Traefik) => Some(MachineForm { secrets: &[], volume: None, built: traefik::machine }),
        (RelationalDatabase | ObjectStorage | Cache | KeyValue | Queue | Stream | Identity | Mail | ReverseProxy, Postgres | Valkey | Seaweedfs | Rustfs | Traefik | Zitadel) => None,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod bases;
mod postgres;
mod seaweedfs;
mod traefik;
mod valkey;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use bases::{
    Base, Build, Closure, ClosureError, Crate, Dockerfile, Dotnet, Evaluation, Files, Images, Input, Package, Pinned, REPO, Roll, SOURCE, SOURCE_DATE_EPOCH, closure, dockerfile, folder, reading,
    rebuild,
};
pub use postgres::{Extension, LIMITS, MAX_IDENTIFIER_LENGTH, POOLER, Postgres, Structure, WORK, WORK_VERSION};
pub use seaweedfs::REGION;
pub use traefik::{BUCKETS, FRONTS};
