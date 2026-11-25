//! One folder per category, one file per member until its second form; bases.
//!
//! A category states the instance its shares sit on, the limit of a share's name, and its property vocabulary, and a member its image pin,
//! options, and the containers of its `machine` form with the secrets they read, each as data the resolver, the document, the store, and the
//! planner read. A member's file enters with its first options or its first form, a product that fills two categories keeps what both share in
//! one module beside them, and its pin sits in one pin file an updater bumps.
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

/// A category of part, by the rows of DESIGN 06.1 that have a first member, written as its words joined by hyphens: one an app requests a share
/// of, or the reverse proxy an environment holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum Category {
    RelationalDatabase,
    ObjectStorage,
    Cache,
    /// Key-value data kept and never evicted, each request on a Valkey server of its own (decisions 484 and 568).
    KeyValue,
    Queue,
    /// A log in a database of its own on the environment's PostgreSQL instance (decision 572).
    Stream,
    /// The directory an app checks tokens of and signs people in through, a project of its own per app (decision 626).
    Identity,
    /// A private queue of its app whose one worker, the relay, submits each message through the category's member (decision 596).
    Mail,
    /// Public traffic of an environment's routes, with its TLS, which an environment holds for every app and no app requests (DESIGN 06.3).
    ReverseProxy,
}

/// A product the catalog integrates, in one category or two, written as its word in lower case, which an app's file types a queue's store by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Member {
    Postgres,
    Valkey,
    Seaweedfs,
    Rustfs,
    Traefik,
    /// The directory of the identity category (decision 596, `research/integrations.md` section 04.1).
    Zitadel,
}

/// What a category states, as data the resolver and the document read.
#[derive(Debug)]
pub struct Interface {
    /// Category and member of the instance a share sits on.
    pub instance: (Category, Member),
    /// Longest name a share may hold inside its member, measured on its owner's text, or none where its member states no limit.
    pub limit: Option<usize>,
    /// What a share's spelling writes for the `.` of its owner's text, which no member of the category refuses (decisions 271 and 446).
    pub dot: char,
    /// Endings a share's spelling may not take, since a member of the category refuses them, so a change of member refuses no share (decision 446).
    pub endings: &'static [&'static str],
    /// Outputs every member of the category emits, each one an environment variable of an app after the name of its need.
    pub properties: &'static [Property],
}

/// An output of a part, or of another app's process, written in upper case with an underscore at each word boundary as the last words of an app's
/// variable (`POOL_URL` of `ZIRBANA_DB_POOL_URL`).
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
    /// How long a stream keeps an entry no group read, as its request states it (decisions 333 and 470).
    Retention,
    /// A database's URL as a role whose every transaction is read-only, at a standby once one exists, so its reads may lag (decision 628).
    ReadUrl,
    /// Whether a connection takes TLS, `true` or `false`, which each URL of the record names in its own form (decision 628).
    Tls,
    /// The address a mail request sends from (decision 596, `research/integrations.md` section 02.2 row 05).
    From,
    /// The directory's issuer, each token's `iss` (decision 626).
    Issuer,
    /// The directory's `/.well-known/openid-configuration` (decision 626).
    DiscoveryUrl,
    /// The keys each token's signature is checked by (decision 626).
    JwksUrl,
    /// The app's project, each token's `aud` (decision 626).
    Audience,
    /// The sign-in client of an identity request stating `callback` (decision 626).
    ClientId,
    /// The sign-in client's secret, on an app with a process alone (decision 626).
    ClientSecret,
    /// The path the directory redirects a person back to (decision 626).
    Callback,
}

/// Whether a property's value holds a credential, which a record of an app's file printed or logged hides: a password, each URL holding it, an S3
/// secret key, and a client's secret (decision 500).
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

/// What each category states:
/// - A share sits on an instance of its category's default member, and a queue's, a mail request's, and a stream's on the environment's
///   PostgreSQL instance (decisions 559, 572, and 596)
/// - PostgreSQL cuts an identifier past `MAX_IDENTIFIER_LENGTH` bytes, so a database's owner text stops short of it by `_owner`, leaving its migrator
///   `<owner>_owner` whole (decision 327), and a bucket's name holds 63 characters at most (decision 273), where a queue's and a stream's name is a
///   value of the work schema's tables, which nothing cuts (decisions 560 and 572), and the login role of a named queue's request holds 63
///   (decision 273)
/// - A share's spelling writes `.` as `_`, and as `-` in a bucket, which holds no `_`, and a bucket's never ends `-s3alias`, which SeaweedFS 4.55
///   refuses (`weed/s3api/s3bucket/s3api_bucket.go:41-43`, decisions 271 and 274)
/// - Each category gives the vocabulary of DESIGN 05 and decisions 333 and 564: a queue and a mail request their store, URL, and name, a
///   stream those and its retention, a database its read-only `READ_URL` beside its pooled one, and a mail request its address (decision 596)
/// - An identity request gives the four values a token check reads (decision 626), and every list ends in `TLS` (decision 628)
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

/// Each port an instance of a member listens on.
///
/// An instance publishes them on its machine's private address where a process on another machine reaches it (decisions 258 and 528): its
/// servers', `RustFS`'s S3 API among them, and a reverse proxy's two entrypoints, HTTP redirected to HTTPS (DESIGN 06.3).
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

/// The image a member's instance runs, as its pin file states it (decisions 482 and 524).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pin {
    /// Its project's image, pulled from one registry and created by this reference, which names its index digest.
    Published(&'static str),
    /// This repository's image, built from the catalog's Dockerfile.
    Built(Built),
}

/// This repository's image of a member (decision 482).
///
/// It is pulled by its platform's manifest digest from each repository in turn, or built here from its Dockerfile on `base` under `epoch` as
/// `SOURCE_DATE_EPOCH`, which reaches that same digest.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Built {
    /// Each repository it is published to at its tag, in the order a pull tries them: the GitHub Container Registry, then Docker Hub (decision 509).
    #[serde(borrow)]
    pub repositories: NEVec<&'static str>,
    /// The image its Dockerfile is built on, by digest, which a build pulls first, since a build with no session pulls none.
    pub base: &'static str,
    /// The seconds since the epoch its files and history are written at.
    pub epoch: u64,
    /// Each platform it is built for, as Docker writes one, with its digests.
    #[serde(borrow)]
    pub platforms: BTreeMap<&'static str, Digests>,
    /// The definition it is built from.
    #[serde(skip, default = "postgres_dockerfile")]
    pub dockerfile: &'static str,
}

/// The digests of one platform's image (decision 482), a pin's text or those a registry answered for an app's image.
///
/// Its manifest's names it on a pull and in the containerd image store, and its config's in Docker's graph-driver store, each store refusing
/// the other's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Digests<D = &'static str> {
    pub manifest: D,
    pub config: D,
}

/// The definition of the PostgreSQL member's image (decision 443).
const fn postgres_dockerfile() -> &'static str { include_str!("postgres.Dockerfile") }

/// The pin of a member's image: one pin per product, so Valkey's serves a cache and kept key-value data alike.
///
/// # Errors
/// The decoder's, where `postgres.pin` holds no record of a built image.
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

/// What reading a member's major from its pin fails at.
#[derive(Debug, thiserror::Error)]
pub enum MajorError {
    #[error(transparent)]
    Pin(#[from] serde_path_to_error::Error<serde_json::Error>),
    /// The text where the pin's tag opens with no whole number.
    #[error(transparent)]
    Tag(#[from] ParseIntError),
}

/// The major a member's instance holds, the first number of its pin's tag, after the `v` Traefik's tags open with (decision 174 and DESIGN 06.7).
///
/// A built image's tag is its first repository's, and the major is the one a writer's `major` names until the catalog keeps an image of an
/// older one.
///
/// # Errors
/// The pin's, or the text where its tag opens with no whole number.
pub fn major(member: Member) -> Result<NonZero<u16>, MajorError> {
    let pinned = pin(member)?;
    let reference = match &pinned {
        Pin::Published(reference) => reference.split_once('@').map_or(*reference, |(reference, _)| reference),
        Pin::Built(Built { repositories, base: _, epoch: _, platforms: _, dockerfile: _ }) => repositories.first(),
    };
    let tag = reference.rsplit_once(':').map_or(reference, |(_, tag)| tag.strip_prefix('v').unwrap_or(tag));
    Ok(tag.split_once('.').map_or(tag, |(major, _)| major).parse()?)
}

/// Whether a database of the PostgreSQL member's image creates the extension `name` (decisions 364 and 443).
///
/// It does for each name `pg_available_extension_versions` of the built image gives, as `postgres.extensions` lists them, and any other is
/// refused at planning by name.
#[must_use]
pub fn creatable(name: &str) -> bool { include_str!("postgres.extensions").lines().any(|listed| listed == name) }

/// Longest identifier PostgreSQL keeps, in bytes, past which it cuts a name in silence: the longest owner text of a named queue's request, whose
/// login role takes that text (decision 273).
pub const MAX_IDENTIFIER_LENGTH: usize = 63;

/// The containers one instance of a member's `machine` form runs: its server, and `PgBouncer` beside PostgreSQL (decision 269), each as the
/// catalog states it or as a later stage holds it.
#[derive(Debug)]
pub struct Machine<S = Server> {
    pub server: S,
    pub pooler: Option<S>,
}

/// A container an instance runs on its member's image, as its create body states it, each secret in it shown by no `Debug`.
#[derive(Debug)]
pub struct Server {
    /// Arguments its image's entrypoint runs.
    pub command: Command,
    /// Each variable its image reads, each holding a secret of the instance.
    pub env: BTreeMap<&'static str, SecretString>,
    /// User it runs as, where none keeps its image's own.
    pub user: Option<&'static str>,
    /// Port it listens on in its network.
    pub port: NonZero<u16>,
    /// Path its kept volume mounts at.
    pub volume: Option<&'static str>,
    /// When it is ready.
    pub ready: Ready,
    /// Files put into it once created and before its first start (decision 452).
    pub uploads: Vec<Upload>,
}

/// A file put into a created container before its first start, owned by its image's user (decision 452).
#[derive(Debug, Clone)]
pub struct Upload {
    pub path: &'static str,
    pub uid: u32,
    pub gid: u32,
    pub bytes: SecretSlice<u8>,
}

/// Two uploads are one where their path, owner, and bytes are, which `secrecy` compares for no secret of its own.
impl PartialEq for Upload {
    fn eq(&self, other: &Self) -> bool {
        let Self { path, uid, gid, bytes } = self;
        (*path, *uid, *gid, bytes.expose_secret()) == (other.path, other.uid, other.gid, other.bytes.expose_secret())
    }
}

/// The name of a derived instance of a member serving a category (decision 270).
///
/// It is the member's word, with the category's appended where the member serves more than one category, so Valkey's are `valkey-cache` and
/// `valkey-key-value`.
#[must_use]
pub fn instance(category: Category, member: Member) -> String {
    match FORMS.iter().filter(|(_, by, ..)| *by == member).count() {
        0 | 1 => member.to_string(),
        _ => format!("{member}-{category}"),
    }
}

/// Each member's `machine` form by the category it serves: the secrets its containers read, and its containers under the secrets the store kept.
///
/// A queue's, a mail request's, and a stream's share sit on PostgreSQL's instance (decisions 109, 572, and 596), kept key-value data runs a
/// Valkey server that evicts nothing (decision 568), and `RustFS`, Traefik, and Zitadel state no `machine` form yet.
const FORMS: [(Category, Member, &[Generated], fn(&Name, &BTreeMap<Generated, SecretString>) -> Option<Machine>); 4] = [
    (Category::RelationalDatabase, Member::Postgres, &[Generated::Password], relational_database::postgres::machine),
    (Category::Cache, Member::Valkey, &[Generated::Password], cache::valkey::machine),
    (Category::KeyValue, Member::Valkey, &[Generated::Password], key_value::valkey::machine),
    (Category::ObjectStorage, Member::Seaweedfs, &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey], object_storage::seaweedfs::machine),
];

/// The secrets the containers of an instance of a member in a category read, which the store draws once and keeps, or none where that member
/// runs no containers of its own in that category.
#[must_use]
pub fn secrets(category: Category, member: Member) -> Option<&'static [Generated]> { FORMS.iter().find(|(served, by, ..)| (*served, *by) == (category, member)).map(|(_, _, secrets, _)| *secrets) }

/// The containers of the instance `instance` of a member in a category, under the secrets the store kept for it.
///
/// None where that member runs no containers of its own in that category, or where `secrets` lacks one of those `secrets` names.
#[must_use]
pub fn machine(category: Category, member: Member, instance: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    FORMS.iter().find(|(served, by, ..)| (*served, *by) == (category, member)).and_then(|(.., form)| form(instance, secrets))
}
