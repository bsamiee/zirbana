use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::Serialize;
use strum::VariantArray;
use zirbana::quantities::{Days, Duration, Size};
use zirbana::reference::{Address, Id, Kind, Origin};
use zirbana::resource::bucket::WebOrigin;
use zirbana::resource::identity::Identity;
use zirbana::resource::postgres::{Extension, Limits, Setting, Structure};
use zirbana_postgres::installation::{Installation, InvalidSettings};

use super::sender_role;
use crate::postgres::{EngineRole, engine_role, installation};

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

    pub fn logins(&self) -> impl Iterator<Item = (&Address, String)> {
        let roles = if matches!(self.kind, ShareKind::Database { .. }) { EngineRole::VARIANTS } else { &[] };
        let own = iter::chain([self.native_name.clone()], roles.iter().map(move |&role| engine_role(&self.native_name, role))).map(move |login| (&self.owner, login));
        own.chain(self.kind.received().flat_map(|(_, senders)| senders.keys()).map(|sender| (sender, sender_role(sender))))
    }

    pub(super) fn database(&self) -> Option<(&str, &BTreeSet<Extension>)> {
        match &self.kind {
            ShareKind::Database { extensions, .. } => Some((self.object(), extensions)),
            ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_) => None,
        }
    }

    pub(crate) fn installation(&self) -> Result<Installation, InvalidSettings> { installation(self.database()) }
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
            Self::Database { queues, streams, .. } => Some(iter::chain(queues, streams)),
            Self::Bucket(_) | Self::Prefix | Self::Identity(_) => None,
        }
        .into_iter()
        .flatten()
    }

    pub(crate) fn retain_messages(&mut self, keeps: impl Fn(&MessageBinding) -> bool) {
        if let Self::Database { queues, streams, .. } = self {
            [queues, streams].into_iter().for_each(|held| held.retain(&keeps));
        }
    }

    pub fn received(&self) -> impl Iterator<Item = (&MessageBinding, &BTreeMap<Address, usize>)> {
        self.messages().filter_map(|message| match &message.delivery {
            DeliveryMode::Stored { senders, .. } => Some((message, senders)),
            DeliveryMode::Forwarded(_) => None,
        })
    }
}

impl fmt::Display for ShareKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lines = match self {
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
                extended.into_iter().chain(configured).chain([limited]).chain(structured).chain(messages).collect_vec()
            }
            Self::Bucket(BucketPolicy { public, expire, lock, origins }) => {
                let access = [if *public { "public" } else { "private" }, if *lock { "locked" } else { "unlocked" }].map(str::to_owned);
                let answered = origins.iter().map(|origin| format!("answers pages of {origin}"));
                vec![format!("bucket {}", iter::chain(access, expire.map(|expire| format!("expires after {expire}"))).chain(answered).format(", "))]
            }
            Self::Prefix | Self::Identity(_) => Vec::new(),
        };
        lines.iter().try_for_each(|line| writeln!(f, "    {line}"))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct BucketPolicy {
    pub public: bool,
    pub expire: Option<Days>,
    pub lock: bool,
    pub origins: BTreeSet<WebOrigin>,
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
