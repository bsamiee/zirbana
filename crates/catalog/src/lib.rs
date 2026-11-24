//! One folder per category, one file per member until its second form; bases.
//!
//! A category states the instance its shares sit on, the limit of a share's name, and its property vocabulary, and a member its image pin
//! and options, each as data the resolver and the document read. A member's folder and file enter with its first options or form, and its
//! pin sits in one pin file an updater bumps.

use core::num::{NonZero, ParseIntError};

mod bases;
mod relational_database;

pub use bases::{Base, Crate, Dotnet, Files, Package};
pub use relational_database::{Postgres, Structure};

/// A category an app requests a share of, by the rows of DESIGN 06.1 that have a first member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    RelationalDatabase,
    ObjectStorage,
    Cache,
    /// Key-value data kept and never evicted, whose share sits on the stream instance (decision 484).
    KeyValue,
    Queue,
    Stream,
}

/// A product the catalog integrates, in one category or two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Member {
    Postgres,
    Valkey,
    Seaweedfs,
    Rustfs,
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
    let (instance, limit, properties) = match category {
        Category::RelationalDatabase => ((category, Member::Postgres), Some(MAX_IDENTIFIER_LENGTH - "_owner".len()), DATABASE),
        Category::ObjectStorage => ((category, Member::Seaweedfs), Some(63), BUCKET),
        Category::Cache => ((category, Member::Valkey), None, CACHE),
        Category::KeyValue => ((Category::Stream, Member::Valkey), None, CACHE),
        Category::Queue => ((Category::RelationalDatabase, Member::Postgres), Some(47), QUEUE),
        Category::Stream => ((category, Member::Valkey), None, QUEUE),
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
    }
    .trim_ascii_end()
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
