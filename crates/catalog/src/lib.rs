//! One folder per category, one file per member until its second form; bases.
//!
//! A category states its property vocabulary, the instance its shares sit on, and the limit of a share's name, and a member its image pin, each as data the resolver reads.

use zirbana_types as _;

mod bases;
mod cache;
mod object_storage;
mod queue;
mod relational_database;
mod reverse_proxy;
mod stream;

pub use relational_database::postgres::UNINSTALLABLE;

/// A category an app requests a share of, by the rows of DESIGN 06.1 that have a first member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    RelationalDatabase,
    ObjectStorage,
    Cache,
    Queue,
    Stream,
}

/// A product the catalog integrates, in one category or two, whose word is the `store` an app's accessor returns for a queue or a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Member {
    Postgres,
    Valkey,
    Seaweedfs,
}

/// A value that selects a form of a member, where no cluster form exists before the cluster step of the build order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Form {
    Machine,
}

/// What a category states, as data the resolver reads.
#[derive(Debug)]
pub struct Interface {
    /// Property vocabulary every member of the category emits, each property one `ZIRBANA_<KEY>_<PROPERTY>` variable of an app (DESIGN 05).
    pub properties: &'static [&'static str],
    /// Category and member of the instance a share sits on.
    pub instance: (Category, Member),
    /// Longest name a share may hold inside its member, measured on its owner's text, or none where its member states no limit.
    pub limit: Option<usize>,
}

/// What each category states:
/// - A cache's vocabulary is empty and object storage's holds its bucket alone: DESIGN 06.4 states a cache's as an address, a credential, and a prefix and names none of
///   them, and SHAPE 05.1 names a bucket alone
/// - A share sits on an instance of its category's default member, and a queue's on the environment's PostgreSQL instance
/// - PostgreSQL cuts an identifier past 63 bytes, and pgmq refuses a queue name past 47 characters
#[must_use]
pub const fn interface(category: Category) -> Interface {
    match category {
        Category::RelationalDatabase =>
            Interface { properties: &["HOST", "PORT", "USER", "PASSWORD", "DATABASE", "URL", "POOL_URL"], instance: (Category::RelationalDatabase, Member::Postgres), limit: Some(63) },
        Category::ObjectStorage => Interface { properties: &["BUCKET"], instance: (Category::ObjectStorage, Member::Seaweedfs), limit: None },
        Category::Cache => Interface { properties: &[], instance: (Category::Cache, Member::Valkey), limit: None },
        Category::Queue => Interface { properties: &["STORE", "URL", "NAME"], instance: (Category::RelationalDatabase, Member::Postgres), limit: Some(47) },
        Category::Stream => Interface { properties: &["STORE", "URL", "NAME"], instance: (Category::Stream, Member::Valkey), limit: None },
    }
}

/// The property vocabulary of a category, as its interface states it.
#[must_use]
pub const fn properties(category: Category) -> &'static [&'static str] { interface(category).properties }

/// The image a member's instance runs, pinned by digest.
///
/// Each digest is its tag's as read on 2026-11-24: PostgreSQL's official image at `19`, the Valkey
/// project's own at `9.2.0` for cache and stream alike, and SeaweedFS's at `4.55`.
#[must_use]
pub const fn image(member: Member) -> &'static str {
    match member {
        Member::Postgres => "postgres:19@sha256:e99b33203b969310f42fd7edf8b3a295ee81a9909a3e2569b3ce87f25b1f4ca0",
        Member::Valkey => "valkey/valkey:9.2.0@sha256:1c2b25b09f354c66fe994733acdf12fcfd4bdf6f3bd92b88a93a70378d884056",
        Member::Seaweedfs => "chrislusf/seaweedfs:4.55@sha256:7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9",
    }
}
