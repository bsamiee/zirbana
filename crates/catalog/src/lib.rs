//! One folder per category, one file per member until its second form; bases.
//!
//! A category states the instance its shares sit on, the limit of a share's name, and its property vocabulary, and a member its image pin and options, each as data
//! the resolver and the document read. A member's folder and file enter with its first options or form, and its pin sits in one pin file an updater bumps.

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
    Queue,
    Stream,
}

/// A product the catalog integrates, in one category or two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Member {
    Postgres,
    Valkey,
    Seaweedfs,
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
/// - PostgreSQL cuts an identifier past 63 bytes, and pgmq refuses a queue name past 47 characters
/// - A relational database gives a direct and a pooled URL beside its parts, a queue and a stream their store, URL, and name (DESIGN 05)
#[must_use]
pub const fn interface(category: Category) -> Interface {
    const QUEUE: &[&str] = &["STORE", "URL", "NAME"];
    match category {
        Category::RelationalDatabase =>
            Interface { instance: (Category::RelationalDatabase, Member::Postgres), limit: Some(63), properties: &["HOST", "PORT", "USER", "PASSWORD", "DATABASE", "URL", "POOL_URL"] },
        Category::ObjectStorage => Interface { instance: (Category::ObjectStorage, Member::Seaweedfs), limit: None, properties: &["BUCKET"] },
        Category::Cache => Interface { instance: (Category::Cache, Member::Valkey), limit: None, properties: &[] },
        Category::Queue => Interface { instance: (Category::RelationalDatabase, Member::Postgres), limit: Some(47), properties: QUEUE },
        Category::Stream => Interface { instance: (Category::Stream, Member::Valkey), limit: None, properties: QUEUE },
    }
}

/// The image a member's instance runs, by digest, as its pin file states it: one pin per product, so Valkey's serves a cache and a stream alike.
#[must_use]
pub const fn image(member: Member) -> &'static str {
    match member {
        Member::Postgres => include_str!("postgres.pin"),
        Member::Valkey => include_str!("valkey.pin"),
        Member::Seaweedfs => include_str!("seaweedfs.pin"),
    }
    .trim_ascii_end()
}

/// Extensions PostgreSQL 19 cannot install, each refused at planning by name (DESIGN 06.6).
pub const UNINSTALLABLE: [&str; 2] = ["timescaledb", "pg_search"];
