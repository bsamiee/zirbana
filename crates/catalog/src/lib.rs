//! One folder per category, one file per member until its second form; bases.
//!
//! A category states the instance its shares sit on and the limit of a share's name, and a member its image pin, each as data the resolver reads. A member's folder
//! and file enter with its first options or form, and its pin sits in one pin file an updater bumps.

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

/// What a category states, as data the resolver reads.
#[derive(Debug)]
pub struct Interface {
    /// Category and member of the instance a share sits on.
    pub instance: (Category, Member),
    /// Longest name a share may hold inside its member, measured on its owner's text, or none where its member states no limit.
    pub limit: Option<usize>,
}

/// What each category states:
/// - A share sits on an instance of its category's default member, and a queue's on the environment's PostgreSQL instance
/// - PostgreSQL cuts an identifier past 63 bytes, and pgmq refuses a queue name past 47 characters
#[must_use]
pub const fn interface(category: Category) -> Interface {
    match category {
        Category::RelationalDatabase => Interface { instance: (Category::RelationalDatabase, Member::Postgres), limit: Some(63) },
        Category::ObjectStorage => Interface { instance: (Category::ObjectStorage, Member::Seaweedfs), limit: None },
        Category::Cache => Interface { instance: (Category::Cache, Member::Valkey), limit: None },
        Category::Queue => Interface { instance: (Category::RelationalDatabase, Member::Postgres), limit: Some(47) },
        Category::Stream => Interface { instance: (Category::Stream, Member::Valkey), limit: None },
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
