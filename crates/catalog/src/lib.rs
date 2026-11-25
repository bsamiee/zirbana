//! One folder per category, one file per member until its second form; bases.
//!
//! A category states the instance its shares sit on, the limit of a share's name, and its property vocabulary, and a member its image pin,
//! options, and the containers of its `machine` form with the secrets they read, each as data the resolver, the document, the store, and the
//! planner read. A member's file enters with its first options or its first form, a product that fills two categories keeps what both share in
//! one module beside them, and its pin sits in one pin file an updater bumps.
#![feature(default_field_values)]

use core::num::{NonZero, ParseIntError};
use std::collections::BTreeMap;

use secrecy::{SecretSlice, SecretString};
use zirbana_types::{Command, Generated, Name, Ready};

mod bases;
mod cache;
mod object_storage;
mod relational_database;
mod stream;
mod valkey;

pub use bases::{Base, Crate, Dotnet, Files, Package};
pub use relational_database::postgres::{Postgres, Structure};

/// A category an app requests a share of, by the rows of DESIGN 06.1 that have a first member, written as its words joined by hyphens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum Category {
    RelationalDatabase,
    ObjectStorage,
    Cache,
    /// Key-value data kept and never evicted, on an instance of its own that a stream's server settings keep (decision 484).
    KeyValue,
    Queue,
    Stream,
    /// Public traffic of an environment's routes, with its TLS, which an environment holds for every app and no app requests (DESIGN 06.3).
    ReverseProxy,
}

/// A product the catalog integrates, in one category or two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Member {
    Postgres,
    Valkey,
    Seaweedfs,
    Rustfs,
    Traefik,
}

/// What a category states, as data the resolver and the document read.
#[derive(Debug)]
pub struct Interface {
    /// Category and member of the instance a share sits on.
    pub instance: (Category, Member),
    /// Longest name a share may hold inside its member, measured on its owner's text, or none where its member states no limit.
    pub limit: Option<usize>,
    /// Outputs every member of the category emits, each one an environment variable of an app after the name of its need.
    pub properties: &'static [&'static str],
}

/// What each category states:
/// - A share sits on an instance of its category's default member, and a queue's on the environment's PostgreSQL instance
/// - PostgreSQL cuts an identifier past `MAX_IDENTIFIER_LENGTH` bytes, so a database's owner text stops short of it by `_owner`, leaving its migrator
///   `<owner>_owner` whole (decision 327), a bucket's name holds 63 characters at most (decision 273), and pgmq refuses a queue name past 47
///   (decision 111), where the login role of each request of a queue, spelled from its own owner text, holds 63 (decisions 273 and 282)
/// - Each category gives the vocabulary of DESIGN 05 and decision 333: a queue and a stream their store, URL, and name
#[must_use]
pub const fn interface(category: Category) -> Interface {
    const DATABASE: &[&str] = &["HOST", "PORT", "USER", "PASSWORD", "DATABASE", "URL", "POOL_URL"];
    const BUCKET: &[&str] = &["ENDPOINT", "REGION", "BUCKET", "ACCESS_KEY_ID", "SECRET_ACCESS_KEY"];
    const CACHE: &[&str] = &["HOST", "PORT", "USER", "PASSWORD", "PREFIX", "URL"];
    const QUEUE: &[&str] = &["STORE", "URL", "NAME"];
    let (instance, limit, properties): (_, _, &[&str]) = match category {
        Category::RelationalDatabase => ((category, Member::Postgres), Some(MAX_IDENTIFIER_LENGTH - "_owner".len()), DATABASE),
        Category::ObjectStorage => ((category, Member::Seaweedfs), Some(63), BUCKET),
        Category::Cache | Category::KeyValue => ((category, Member::Valkey), None, CACHE),
        Category::Queue => ((Category::RelationalDatabase, Member::Postgres), Some(47), QUEUE),
        Category::Stream => ((category, Member::Valkey), None, QUEUE),
        Category::ReverseProxy => ((category, Member::Traefik), None, &[]),
    };
    Interface { instance, limit, properties }
}

/// The image a member's instance runs, by digest, as its pin file states it: one pin per product, so Valkey's serves a cache and a stream alike.
#[must_use]
pub const fn image(member: Member) -> &'static str {
    match member {
        Member::Postgres => include_str!("postgres.pin"),
        Member::Valkey => include_str!("valkey.pin"),
        Member::Seaweedfs => include_str!("seaweedfs.pin"),
        Member::Rustfs => include_str!("rustfs.pin"),
        Member::Traefik => include_str!("traefik.pin"),
    }
    .trim_ascii_end()
}

/// Each port an instance of a member listens on.
///
/// An instance publishes them on its machine's private address where a process on another machine reaches it (decisions 258 and 528): its
/// servers', and a reverse proxy's two entrypoints, HTTP redirected to HTTPS (DESIGN 06.3). `RustFS` states no `machine` form yet, so none.
#[must_use]
pub const fn ports(member: Member) -> &'static [NonZero<u16>] {
    match member {
        Member::Postgres => &relational_database::postgres::PORTS,
        Member::Valkey => &[valkey::PORT],
        Member::Seaweedfs => &[object_storage::seaweedfs::S3],
        Member::Rustfs => &[],
        Member::Traefik => const { &[NonZero::new(80).unwrap(), NonZero::new(443).unwrap()] },
    }
}

/// The major a member's instance holds, the first number of its pin's tag, and the one major a writer's `major` names until the catalog keeps an
/// image of an older one (decision 174 and DESIGN 06.7).
///
/// # Errors
/// The text where the pin's tag opens with no whole number.
pub fn major(member: Member) -> Result<NonZero<u16>, ParseIntError> {
    let pin = image(member);
    let reference = pin.split_once('@').map_or(pin, |(reference, _)| reference);
    let tag = reference.rsplit_once(':').map_or(reference, |(_, tag)| tag);
    tag.split_once('.').map_or(tag, |(major, _)| major).parse()
}

/// Extensions no database of the member's image creates, each refused at planning by name (DESIGN 06.6 and decision 364).
///
/// `timescaledb` and `pg_search` install on no PostgreSQL 19, and `pg_cron` enters no image (decision 319).
pub const UNINSTALLABLE: [&str; 3] = ["timescaledb", "pg_search", "pg_cron"];

/// Longest identifier PostgreSQL keeps, in bytes, past which it cuts a name in silence: the longest owner text of a named queue's request, whose
/// login role takes that text (decisions 273 and 282).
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
#[derive(Debug)]
pub struct Upload {
    pub path: &'static str,
    pub uid: u32,
    pub gid: u32,
    pub bytes: SecretSlice<u8>,
}

/// Each member's `machine` form by the category it serves: the secrets its containers read, and its containers under the secrets the store kept.
///
/// A queue's share sits on PostgreSQL's instance (decision 109), kept key-value data runs the stream's server (decision 484), and `RustFS` states
/// no `machine` form yet.
const FORMS: [(Category, Member, &[Generated], fn(&Name, &BTreeMap<Generated, SecretString>) -> Option<Machine>); 5] = [
    (Category::RelationalDatabase, Member::Postgres, &[Generated::Password], relational_database::postgres::machine),
    (Category::Cache, Member::Valkey, &[Generated::Password], cache::valkey::machine),
    (Category::KeyValue, Member::Valkey, &[Generated::Password], stream::valkey::machine),
    (Category::Stream, Member::Valkey, &[Generated::Password], stream::valkey::machine),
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
