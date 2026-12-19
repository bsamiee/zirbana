use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde::{Deserialize, Serialize};

use self::postgres::{ENGINE_ROLE_SUFFIX, MAX_IDENTIFIER_LENGTH};
use crate::{Category, Generated, Name, Ready, Role, Stop};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, strum::IntoStaticStr)]
#[serde(rename_all = "lowercase")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(rename = "Member", description = "A member of the catalog that serves its category in place of the category's default.")]
#[serde(rename_all = "lowercase")]
pub enum MemberOverride {
    #[schemars(description = "The member `rustfs`, for object storage.")]
    #[schemars(transform = Role::Builder { name: "rustfs", module: "zirbana", positional: vec![] })]
    Rustfs,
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
pub enum ClientType {
    PublicClient,
    ConfidentialClient,
}

impl ClientType {
    #[must_use]
    pub const fn properties(self) -> &'static [Property] {
        match self {
            Self::PublicClient => &[Property::ClientId, Property::Callback],
            Self::ConfidentialClient => &[Property::ClientId, Property::ClientSecret, Property::Callback, Property::Scopes],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceMode {
    Deployed,
    Fixture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Routing {
    Direct,
    Proxied,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Interface {
    pub instance: (Category, Member),
    pub limit: Option<usize> = None,
    pub dot: char = '_',
    pub endings: &'static [&'static str] = &[],
    pub routing: Routing = Routing::Direct,
    pub properties: &'static [Property],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pin {
    pub reference: &'static str,
    pub digest: &'static str,
}

impl Pin {
    const fn published(reference: &'static str) -> Option<Self> {
        match digest(reference) {
            Some(digest) => Some(Self { reference, digest }),
            None => None,
        }
    }
}

impl From<Member> for Pin {
    fn from(member: Member) -> Self {
        match member {
            Member::Postgres => const { Self::published(postgres::PIN).unwrap() },
            Member::Valkey => const { Self::published(valkey::PIN).unwrap() },
            Member::Seaweedfs => const { Self::published(seaweedfs::PIN).unwrap() },
            Member::Rustfs => const { Self::published(rustfs::PIN).unwrap() },
            Member::Traefik => const { Self::published(traefik::PIN).unwrap() },
            Member::Zitadel => const { Self::published(zitadel::PIN).unwrap() },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Digests<D> {
    pub manifest: D,
    pub config: D,
}

#[derive(Debug)]
pub struct Service {
    pub name: Option<&'static str> = None,
    pub command: NEVec<String>,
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
    probe_ports: &'static [NonZero<u16>],
    ready: fn(NonZero<u16>) -> Ready<NonZero<u16>>,
    built: fn(&Name, ServiceMode, &BTreeMap<Generated, SecretString>) -> NEVec<Service>,
}

impl MachineForm {
    #[must_use]
    pub const fn secrets(&self) -> &'static [Generated] { self.secrets }

    #[must_use]
    pub const fn volume(&self) -> Option<&'static str> { self.volume }

    #[must_use]
    pub fn readiness(&self) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> { self.probe_ports.iter().map(|&port| (port, (self.ready)(port))).collect() }

    pub fn services(&self, instance: &Name, serving: ServiceMode, secrets: &BTreeMap<Generated, SecretString>) -> Result<NEVec<Service>, NEVec<Generated>> {
        let missing = self.secrets.iter().filter(|word| !secrets.contains_key(word)).copied().collect();
        NEVec::try_from_vec(missing).map_or(Ok(()), Err)?;
        let mut services = (self.built)(instance, serving, secrets);
        if matches!(serving, ServiceMode::Fixture) {
            services.iter_mut().for_each(|service| service.volume = None);
        }
        Ok(services)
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
        Category::ObjectStorage => Interface { instance: (category, Member::Seaweedfs), limit: Some(63), dot: '-', endings: &["-s3alias"], routing: Routing::Proxied, properties: BUCKET },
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
    const fn after(bytes: &[u8]) -> Option<usize> {
        match bytes {
            [b'@', rest @ ..] => Some(rest.len()),
            [] | [_] => None,
            _ => {
                let (left, right) = bytes.split_at(bytes.len() / 2);
                match after(left) {
                    Some(length) => Some(length + right.len()),
                    None => after(right),
                }
            }
        }
    }
    match after(reference.as_bytes()) {
        Some(length) => Some(reference.split_at(reference.len() - length).1),
        None => None,
    }
}

#[must_use]
pub const fn major(member: Member) -> NonZero<u16> {
    const fn majored(bytes: &[u8], major: u16, reading: bool) -> Option<NonZero<u16>> {
        match bytes {
            [] | [b'@', ..] => NonZero::new(major),
            [b':', rest @ ..] => majored(rest, 0, true),
            [b'/', rest @ ..] => majored(rest, 0, false),
            [b'v', rest @ ..] if reading && major == 0 => majored(rest, major, true),
            [digit @ b'0'..=b'9', rest @ ..] if reading => majored(rest, major * 10 + (*digit - b'0') as u16, true),
            [_, rest @ ..] => majored(rest, major, false),
        }
    }
    match member {
        Member::Postgres => const { majored(postgres::PIN.as_bytes(), 0, false).unwrap() },
        Member::Valkey => const { majored(valkey::PIN.as_bytes(), 0, false).unwrap() },
        Member::Seaweedfs => const { majored(seaweedfs::PIN.as_bytes(), 0, false).unwrap() },
        Member::Rustfs => const { majored(rustfs::PIN.as_bytes(), 0, false).unwrap() },
        Member::Traefik => const { majored(traefik::PIN.as_bytes(), 0, false).unwrap() },
        Member::Zitadel => const { majored(zitadel::PIN.as_bytes(), 0, false).unwrap() },
    }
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
    let valkey = MachineForm { secrets: &[Generated::Password], volume: Some(valkey::VOLUME), probe_ports: &[valkey::PORT], ready: valkey::ready, built: valkey::cache };
    match (category, member) {
        (RelationalDatabase, Postgres) =>
            Some(MachineForm { secrets: &[Generated::Password], volume: Some(postgres::VOLUME), probe_ports: &postgres::PORTS, ready: postgres::ready, built: postgres::services }),
        (Cache, Valkey) => Some(valkey),
        (KeyValue, Valkey) => Some(MachineForm { built: valkey::key_value, ..valkey }),
        (ObjectStorage, Seaweedfs) => Some(MachineForm {
            secrets: &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey],
            volume: Some(seaweedfs::VOLUME),
            probe_ports: &[seaweedfs::PORT],
            ready: seaweedfs::ready,
            built: seaweedfs::services,
        }),
        (ReverseProxy, Traefik) => Some(MachineForm { secrets: &[], volume: None, probe_ports: &[traefik::PING], ready: traefik::ready, built: traefik::services }),
        (RelationalDatabase | ObjectStorage | Cache | KeyValue | Queue | Stream | Identity | Mail | ReverseProxy, Postgres | Valkey | Seaweedfs | Rustfs | Traefik | Zitadel) => None,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod postgres;
mod rustfs;
pub mod seaweedfs;
pub mod traefik;
mod valkey;
mod zitadel;
