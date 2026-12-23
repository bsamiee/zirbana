use core::num::NonZero;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, DigestAlgorithm};
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use self::postgres::{ENGINE_ROLE_SUFFIX, MAX_IDENTIFIER_LENGTH};
use crate::category::Category;
use crate::contract::Role;
use crate::names::Name;
use crate::process::{Ready, Stop};
use crate::provider::aws;
use crate::secret::Generated;

#[expect(clippy::expect_used, reason = "The bundled TOML inventory lists concrete OCI image pins")]
static IMAGES: LazyLock<BTreeMap<String, Pin>> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("a pinned OCI image inventory"));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, core::marker::ConstParamTy, Deserialize, Serialize, derive_more::Display, strum::IntoStaticStr)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase", const_into_str)]
pub enum Member {
    Postgres,
    Valkey,
    Redis,
    Seaweedfs,
    Rustfs,
    Traefik,
    Zitadel,
    Cloudflared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "Member", description = "A member of the catalog that serves its category in place of the category's default.")]
#[serde(rename_all = "lowercase")]
pub enum MemberOverride {
    #[schemars(description = "Use Redis for cache and durable key-value storage.")]
    #[schemars(transform = Role::Builder { name: "redis", module: "zirbana", positional: vec![] })]
    Redis,
    #[schemars(description = "The member `rustfs`, for object storage.")]
    #[schemars(transform = Role::Builder { name: "rustfs", module: "zirbana", positional: vec![] })]
    Rustfs,
}

impl MemberOverride {
    #[must_use]
    pub const fn targets(self) -> &'static [(Category, Member)] {
        match self {
            Self::Redis => &[(Category::Cache, Member::Redis), (Category::KeyValue, Member::Redis)],
            Self::Rustfs => &[(Category::ObjectStorage, Member::Rustfs)],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "SCREAMING_SNAKE_CASE")]
#[from_str(rename_all = "SCREAMING_SNAKE_CASE")]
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
    ForcePathStyle,
    RequestChecksumCalculation,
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

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("port {port} of `{instance}`")]
pub struct InstancePort {
    pub instance: Name,
    pub port: NonZero<u16>,
}

#[derive(Debug)]
pub struct Interface {
    pub instance: Option<(Category, Member)>,
    pub limit: Option<usize> = None,
    pub dot: char = '_',
    reserved: Option<fn(&str) -> bool> = None,
    pub routing: Routing = Routing::Direct,
    pub properties: &'static [Property],
}

impl Interface {
    #[must_use]
    pub fn reserves_name(&self, name: &str) -> bool { self.reserved.is_some_and(|reserved| reserved(name)) }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, derive_more::Display)]
#[display("{reference}")]
pub struct Pin {
    pub reference: Reference,
    pub digest: Digest,
}

impl Pin {
    #[expect(clippy::expect_used, reason = "The bundled catalog declares every release image")]
    fn published(name: &str) -> &'static Self { IMAGES.get(name).expect("a published OCI image") }
}

impl core::str::FromStr for Pin {
    type Err = crate::errors::Refusal;

    fn from_str(image: &str) -> Result<Self, Self::Err> {
        use crate::errors::{Refusal, Rule};
        let (reference, digest) = crate::registry::referenced(image)?;
        let digest = digest
            .filter(|digest| *digest.algorithm() == DigestAlgorithm::Sha256)
            .ok_or_else(|| Refusal::Value { rule: Rule::Reference, found: image.to_owned() })?;
        Ok(Self { reference, digest })
    }
}

impl From<Member> for Pin {
    fn from(member: Member) -> Self { member.pin().clone() }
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
        | Property::ForcePathStyle
        | Property::RequestChecksumCalculation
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
        AccessKeyId, App, Audience, Bucket, Database, DiscoveryUrl, Endpoint, ForcePathStyle, From, Host, Issuer, JwksUrl, Name, Password, PoolUrl, Port, Prefix, ReadUrl, Region,
        RequestChecksumCalculation, SecretAccessKey, Store, Tls, Url, User,
    };
    const DATABASE: &[Property] = &[Host, Port, User, Password, Database, Url, PoolUrl, ReadUrl, Tls];
    const BUCKET: &[Property] = &[Endpoint, Region, Bucket, AccessKeyId, SecretAccessKey, Tls, ForcePathStyle, RequestChecksumCalculation];
    const CACHE: &[Property] = &[Host, Port, User, Password, Prefix, Url, Tls];
    let relational = Some((Category::RelationalDatabase, Member::Postgres));
    match category {
        Category::RelationalDatabase => Interface { instance: relational, limit: Some(MAX_IDENTIFIER_LENGTH - ENGINE_ROLE_SUFFIX), properties: DATABASE, .. },
        Category::ObjectStorage =>
            Interface { instance: Some((category, Member::Seaweedfs)), limit: Some(63), dot: '-', reserved: Some(aws::reserves_bucket_name), routing: Routing::Proxied, properties: BUCKET },
        Category::Cache | Category::KeyValue => Interface { instance: Some((category, Member::Valkey)), properties: CACHE, .. },
        Category::Queue => Interface { instance: relational, properties: &[Store, Url, Name, Tls], .. },
        Category::Stream => Interface { instance: relational, properties: &[Store, Url, Name, App, Tls], .. },
        Category::Mail => Interface { instance: relational, properties: &[Store, Url, Name, From, Tls], .. },
        Category::Identity => Interface { instance: Some((category, Member::Zitadel)), properties: &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls], .. },
        Category::ReverseProxy => Interface { instance: Some((category, Member::Traefik)), properties: &[], .. },
        Category::Process => Interface { instance: None, properties: &[Host, Port, Url], .. },
    }
}

#[must_use]
pub const fn ports(member: Member) -> &'static [NonZero<u16>] {
    match member {
        Member::Postgres => &postgres::PORTS,
        Member::Redis | Member::Valkey => &[redis::PORT],
        Member::Seaweedfs => &[seaweedfs::PORT],
        Member::Rustfs => const { &[NonZero::new(9000).unwrap()] },
        Member::Traefik | Member::Cloudflared => &[],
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
#[expect(clippy::expect_used, reason = "Each release image is pinned to a tag beginning with a nonzero release major")]
pub fn major(member: Member) -> NonZero<u16> {
    let reference = &member.pin().reference;
    reference.tag().and_then(|tag| tag.trim_start_matches('v').split(|letter: char| !letter.is_ascii_digit()).next()).and_then(|major| major.parse().ok()).expect("a published release major")
}

impl Member {
    #[must_use]
    pub fn pin(self) -> &'static Pin { Pin::published(self.into_str()) }
}

#[must_use]
#[expect(clippy::expect_used, reason = "`main` and each category's kebab-case word are lowercase words joined by one `-`, all `Name` admits")]
pub fn instance(category: Category) -> Name {
    let word = match category {
        Category::RelationalDatabase => "main".to_owned(),
        Category::ObjectStorage | Category::Cache | Category::KeyValue | Category::Queue | Category::Stream | Category::Identity | Category::Mail | Category::ReverseProxy | Category::Process =>
            category.to_string(),
    };
    Name::try_new(word).expect("a category's word")
}

#[must_use]
pub const fn form(category: Category, member: Member) -> Option<MachineForm> {
    use Category::{ObjectStorage, RelationalDatabase, ReverseProxy};
    use Member::{Postgres, Redis, Seaweedfs, Traefik, Valkey};
    match (category, member) {
        (RelationalDatabase, Postgres) =>
            Some(MachineForm { secrets: &[Generated::Password], volume: Some(postgres::VOLUME), probe_ports: &postgres::PORTS, ready: postgres::ready, built: postgres::services }),
        (category, Valkey) => redis::form::<{ Valkey }>(category),
        (category, Redis) => redis::form::<{ Redis }>(category),
        (ObjectStorage, Seaweedfs) => Some(MachineForm {
            secrets: &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey],
            volume: Some(seaweedfs::VOLUME),
            probe_ports: &[seaweedfs::PORT],
            ready: seaweedfs::ready,
            built: seaweedfs::services,
        }),
        (ReverseProxy, Traefik) => Some(MachineForm { secrets: &[], volume: None, probe_ports: &[traefik::ADMIN_PORT], ready: traefik::ready, built: traefik::services }),
        _ => None,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod postgres;
pub mod redis;
pub mod seaweedfs;
pub mod traefik;
