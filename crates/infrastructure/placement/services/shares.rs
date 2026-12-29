use core::{fmt, iter, num::NonZero};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::Serialize;
use strum::VariantArray;
use zirbana::project::{Rename, Renames};
use zirbana::quantities::{Days, Duration, Size};
use zirbana::reference::{Address, Id, Kind, Origin};
use zirbana::resource::postgres::{Extension, Limits, Structure};
use zirbana::resource::{Identity, bucket::WebOrigin};
use zirbana::values::SettingValue;
use zirbana_postgres::installation::{Installation, InvalidSettings};

use crate::postgres::{EngineRole, engine_role, installation};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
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
    pub fn sources(&self) -> impl Iterator<Item = &Address> { iter::chain([&self.owner], self.kind.received().map(|(message, _)| &message.name)) }

    #[must_use]
    pub fn object(&self) -> &str { self.origin.id().unwrap_or(&self.native_name) }

    #[must_use]
    pub const fn is_read(&self) -> bool { matches!(self.origin, Origin::Existing(_)) }

    pub fn logins(&self) -> impl Iterator<Item = (&Address, Cow<'_, str>)> {
        let roles = self.database().into_iter().flat_map(|_| EngineRole::VARIANTS).map(move |&role| Cow::Owned(engine_role(&self.native_name, role)));
        let own = iter::chain([Cow::Borrowed(self.native_name.as_str())], roles).map(move |login| (&self.owner, login));
        own.chain(self.kind.received().flat_map(|(_, senders)| senders).map(|(owner, sender)| (owner, Cow::Borrowed(sender.role.as_str()))))
    }

    pub(super) fn database(&self) -> Option<(&str, &BTreeSet<Extension>)> {
        match &self.kind {
            ShareKind::Database { extensions, .. } => Some((self.object(), extensions)),
            ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_) => None,
        }
    }

    pub(crate) fn installation(&self) -> Result<Installation, InvalidSettings> { installation(self.database()) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ShareKind {
    Database {
        extensions: BTreeSet<Extension>,
        settings: BTreeMap<String, SettingValue> = BTreeMap::new(),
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
            Self::Database { queues, streams, .. } => Some(iter::chain(queues, streams)),
            Self::Bucket(_) | Self::Prefix | Self::Identity(_) => None,
        }
        .into_iter()
        .flatten()
    }

    pub fn received(&self) -> impl Iterator<Item = (&MessageBinding, &BTreeMap<Address, DirectSender>)> { self.messages().filter_map(|message| Some((message, message.delivery.senders()?))) }
}

impl fmt::Display for ShareKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database { extensions, settings, structure, limits: Limits { reserved_connections, temp_file_percent }, .. } => {
                let releases = extensions.iter().map(|extension| iter::chain([extension.name()], extension.version()).format(" "));
                let extended = (!extensions.is_empty()).then(|| format!("extensions {}", releases.format(", ")));
                let configured = settings.iter().map(|(name, value)| format!("PostgreSQL {name} = {value}"));
                let temporary = temp_file_percent.map(|percent| format!("temporary files up to {percent}% of the free disk"));
                let limited = iter::chain([format!("direct connections reserved {reserved_connections}")], temporary).join(", ");
                let structured = structure.iter().map(|Structure { folder, allow, .. }| {
                    let permitted = (!allow.is_empty()).then(|| format!("permits {}", allow.iter().format(", ")));
                    iter::chain([format!("structure at {}", folder.display())], permitted).join(", ")
                });
                let messages = self.messages().map(|message| format!("{} {message}", message.name.kind()));
                extended.into_iter().chain(configured).chain([limited]).chain(structured).chain(messages).try_for_each(|line| writeln!(f, "    {line}"))
            }
            Self::Bucket(BucketPolicy { public, expire, lock, origins }) => {
                let access = [if *public { "public" } else { "private" }, if *lock { "locked" } else { "unlocked" }].map(str::to_owned);
                let answered = origins.iter().map(|origin| format!("answers pages of {origin}"));
                let policies = iter::chain(access, expire.map(|expire| format!("expires after {expire}"))).chain(answered);
                writeln!(f, "    bucket {}", policies.format(", "))
            }
            Self::Prefix | Self::Identity(_) => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
pub struct BucketPolicy {
    pub public: bool,
    pub expire: Option<Days>,
    pub lock: bool,
    pub origins: BTreeSet<WebOrigin>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("{name} {delivery}")]
pub struct MessageBinding {
    pub name: Address,
    #[serde(rename = "native")]
    pub native_name: String,
    #[serde(flatten)]
    pub delivery: DeliveryMode,
}

impl MessageBinding {
    pub fn renamed(self, renames: &Renames) -> Result<Self, Address> { Ok(Self { name: self.name.renamed(renames), delivery: self.delivery.renamed(renames)?, ..self }) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, Serialize, schemars::JsonSchema)]
pub struct DirectSender {
    pub role: String,
    pub replicas: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryMode {
    #[display("stays here for {retention}, senders [{}]", senders.keys().format(", "))]
    Stored { retention: Duration, partition: Option<NonZero<u32>>, size: Option<Size>, senders: BTreeMap<Address, DirectSender> },
    #[display("lives with {_0}")]
    Forwarded(Id<{ Kind::App }>),
}

impl DeliveryMode {
    #[must_use]
    pub const fn senders(&self) -> Option<&BTreeMap<Address, DirectSender>> {
        match self {
            Self::Stored { senders, .. } => Some(senders),
            Self::Forwarded(_) => None,
        }
    }

    pub fn renamed(self, renames: &Renames) -> Result<Self, Address> {
        match self {
            Self::Forwarded(app) => Ok(Self::Forwarded(app.renamed(renames))),
            Self::Stored { retention, partition, size, senders } => {
                let mut moved = BTreeMap::new();
                for (owner, sender) in senders {
                    moved.try_insert(owner.renamed(renames), sender).map_err(|taken| taken.entry.key().clone())?;
                }
                Ok(Self::Stored { retention, partition, size, senders: moved })
            }
        }
    }
}
