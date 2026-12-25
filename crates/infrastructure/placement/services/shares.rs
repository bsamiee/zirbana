use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::Serialize;
use zirbana::quantities::{Days, Duration, Size};
use zirbana::reference::{Address, Id, Kind, Origin};
use zirbana::resource::identity::Identity;
use zirbana::resource::postgres::{Extension, Limits, Setting, Structure};
use zirbana_postgres::installation::{Installation, InvalidSettings};

use crate::postgres::installation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Share {
    pub owner: Address,
    #[serde(flatten)]
    pub kind: ShareKind,
    #[serde(rename = "name")]
    pub native_name: String,
    #[serde(flatten)]
    pub origin: Origin,
    pub replicas: usize,
}

impl Share {
    #[must_use]
    pub fn object(&self) -> &str { self.origin.id().unwrap_or(&self.native_name) }

    #[must_use]
    pub const fn is_read(&self) -> bool { matches!(self.origin, Origin::Existing(_)) }

    pub(crate) fn installation(&self) -> Result<Installation, InvalidSettings> {
        match &self.kind {
            ShareKind::Database { extensions, .. } => installation([(self.object(), extensions)]),
            _ => Ok(Installation::default()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ShareKind {
    Database {
        extensions: BTreeSet<Extension>,
        settings: BTreeMap<String, Setting> = BTreeMap::new(),
        structure: Option<Structure>,
        limits: Limits = Limits { .. },
        queues: BTreeSet<MessageBinding> = BTreeSet::new(),
        streams: BTreeSet<MessageBinding> = BTreeSet::new(),
    },
    Bucket(BucketPolicy),
    Prefix,
    Identity(Identity),
}

impl ShareKind {
    pub fn messages(&self) -> impl Iterator<Item = &MessageBinding> {
        match self {
            Self::Database { queues, streams, .. } => Some(queues.iter().chain(streams)),
            Self::Bucket(_) | Self::Prefix | Self::Identity(_) => None,
        }
        .into_iter()
        .flatten()
    }

    pub(super) fn received_queues(&self) -> impl Iterator<Item = (&Address, &BTreeMap<Address, usize>)> {
        let queues = match self {
            Self::Database { queues, .. } => Some(queues),
            Self::Bucket(_) | Self::Prefix | Self::Identity(_) => None,
        };
        queues.into_iter().flatten().filter_map(|work| match &work.delivery {
            DeliveryMode::Stored { retention: _, partition: _, size: _, senders } => Some((&work.name, senders)),
            DeliveryMode::Forwarded(_) => None,
        })
    }
}

impl fmt::Display for ShareKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database { extensions, settings, structure, limits: Limits { reserved_connections, temp_file_percent }, queues, streams } => {
                if !extensions.is_empty() {
                    let releases =
                        extensions.iter().format_with(", ", |extension, write| write(&extension.version().into_iter().fold(extension.name().to_owned(), |name, version| format!("{name} {version}"))));
                    writeln!(f, "    extensions {releases}")?;
                }
                settings.iter().try_for_each(|(name, value)| writeln!(f, "    PostgreSQL {name} = {value}"))?;
                write!(f, "    direct connections reserved {reserved_connections}")?;
                temp_file_percent.iter().try_for_each(|percent| write!(f, ", temporary files up to {percent}% of the free disk"))?;
                writeln!(f)?;
                structure.iter().try_for_each(|structure| {
                    write!(f, "    structure at {}", structure.folder.display())?;
                    if !structure.allow.is_empty() {
                        write!(f, ", permits {}", structure.allow.iter().format(", "))?;
                    }
                    writeln!(f)
                })?;
                queues.iter().try_for_each(|queue| writeln!(f, "    queue {queue}"))?;
                streams.iter().try_for_each(|stream| writeln!(f, "    stream {stream}"))
            }
            Self::Bucket(BucketPolicy { public, expire, lock }) => {
                write!(f, "    bucket {}, {}", if *public { "public" } else { "private" }, if *lock { "locked" } else { "unlocked" })?;
                expire.iter().try_for_each(|expire| write!(f, ", expires after {expire}"))?;
                writeln!(f)
            }
            Self::Prefix | Self::Identity(_) => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct BucketPolicy {
    pub public: bool,
    pub expire: Option<Days>,
    pub lock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[display("{name} {delivery}")]
pub struct MessageBinding {
    pub name: Address,
    #[serde(rename = "native")]
    pub native_name: String,
    #[serde(flatten)]
    pub delivery: DeliveryMode,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryMode {
    #[display("stays here for {retention}, senders [{}]", senders.keys().format(", "))]
    Stored { retention: Duration, partition: Option<NonZero<u32>>, size: Option<Size>, senders: BTreeMap<Address, usize> },
    #[display("lives with {_0}")]
    Forwarded(Id<{ Kind::App }>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------
