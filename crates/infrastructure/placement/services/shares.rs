use core::{fmt, iter, num::NonZero};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use serde::{Deserialize, Deserializer, Serialize};
use strum::VariantArray;
use zirbana::app::App;
use zirbana::quantities::{Days, Duration, Size};
use zirbana::reference::{Address, Id, Kind, Origin};
use zirbana::resource::postgres::{Extension, Limits, Postgres, Structure};
use zirbana::resource::{Identity, bucket::WebOrigin};
use zirbana::values::SettingValue;
use zirbana_postgres::installation::{Installation, InvalidSettings};

use crate::postgres::{EngineRole, engine_role, installation};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SHARES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, schemars::JsonSchema, zirbana::Rewrite)]
pub struct Share {
    pub owner: Address,
    #[serde(rename = "name")]
    pub native_name: String,
    #[serde(flatten)]
    pub origin: Origin,
    #[serde(flatten)]
    pub kind: ShareKind,
    pub replicas: usize,
}

impl Share {
    pub fn sources(&self) -> impl Iterator<Item = &Address> { iter::chain([&self.owner], self.kind.messages().filter(|message| message.delivery.is_stored()).map(|message| &message.name)) }

    pub fn object(&self) -> &str { self.origin.id().unwrap_or(&self.native_name) }

    pub fn structure(&self) -> Option<&Structure> { self.kind.try_as_database_ref()?.structure.as_ref() }

    pub fn policy(&self) -> Option<&BucketPolicy> { self.kind.try_as_bucket_ref().filter(|_| !self.is_read()) }

    pub const fn is_read(&self) -> bool { matches!(self.origin, Origin::Existing(_)) }

    pub fn logins(&self) -> impl Iterator<Item = (&Address, Cow<'_, str>)> {
        let roles = self.database().into_iter().flat_map(|_| EngineRole::VARIANTS).map(move |&role| Cow::Owned(engine_role(&self.native_name, role)));
        let own = iter::chain([Cow::Borrowed(self.native_name.as_str())], roles).map(move |login| (&self.owner, login));
        own.chain(self.kind.senders().map(|(owner, sender)| (owner, Cow::Borrowed(sender.role.as_str()))))
    }

    pub(super) fn database(&self) -> Option<(&str, &BTreeSet<Extension>)> { Some((self.object(), &self.kind.try_as_database_ref()?.extensions)) }

    pub(crate) fn installation(&self) -> Result<Installation, InvalidSettings> { installation(self.database()) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, strum::EnumTryAs, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ShareKind {
    Database(DatabaseShare),
    Bucket(BucketPolicy),
    #[serde(deserialize_with = "no_settings")]
    Prefix,
    Identity(Identity),
}

impl ShareKind {
    pub fn messages(&self) -> impl Iterator<Item = &MessageBinding> { self.try_as_database_ref().into_iter().flat_map(|database| &database.messages) }

    pub fn senders(&self) -> impl Iterator<Item = (&Address, &DirectSender)> { self.messages().flat_map(|message| message.delivery.senders()) }
}

impl fmt::Display for ShareKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(DatabaseShare { extensions, settings, structure, max_staleness, limits: Limits { reserved_connections, temp_files, unused_space }, messages }) => {
                let releases = extensions.iter().map(|extension| iter::chain([extension.name()], extension.version()).format(" "));
                let extended = (!extensions.is_empty()).then(|| format!("extensions {}", releases.format(", ")));
                let configured = settings.iter().map(|(name, value)| format!("PostgreSQL {name} = {value}"));
                let temporary = temp_files.map(|part| format!("temporary files up to {part} of the free disk"));
                let unused = (*unused_space != Limits::default().unused_space).then(|| format!("tables rewritten above {unused_space} of unused space"));
                let stale = max_staleness.map(|age| format!("reads up to {age} old from a standby"));
                let limited = chain!([format!("direct connections reserved {reserved_connections}")], temporary, unused, stale).join(", ");
                let structured = structure.iter().map(|structure| {
                    let permitted = structure.approved().into_iter().map(|hazard| format!("permits {hazard}"));
                    let renamed = structure.renames.pairs().filter_map(|(former, renamed)| Some(format!("{former} becomes {}", renamed.path(former)?)));
                    let partitioned = structure.partitions.keys().map(|table| format!("partitions of {table}"));
                    chain!([format!("structure at {}", structure.folder.display())], renamed, permitted, partitioned).join(", ")
                });
                let messages = messages.iter().map(|message| format!("{} {message}", message.name.kind()));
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatabaseShare {
    pub extensions: BTreeSet<Extension> = BTreeSet::new(),
    pub settings: BTreeMap<String, SettingValue> = BTreeMap::new(),
    pub structure: Option<Structure> = None,
    pub max_staleness: Option<Duration> = None,
    pub limits: Limits = Limits { .. },
    pub messages: BTreeSet<MessageBinding> = BTreeSet::new(),
}

impl DatabaseShare {
    pub fn ordered(app: &App, postgres: &Postgres) -> Self {
        let Postgres { extensions, settings, structure: _, queries: _, limits, max_staleness, copies: _, options: _ } = postgres.clone();
        Self { extensions, settings, structure: app.structure(postgres), max_staleness, limits, messages: BTreeSet::new() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(deny_unknown_fields)]
pub struct BucketPolicy {
    pub public: bool,
    pub expire: Option<Days>,
    pub lock: bool,
    pub origins: BTreeSet<WebOrigin>,
}

// --- [MESSAGES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, schemars::JsonSchema, zirbana::Rewrite)]
#[display("{name} {delivery}")]
pub struct MessageBinding {
    pub name: Address,
    #[serde(rename = "native")]
    pub native_name: String,
    #[serde(flatten)]
    pub delivery: Delivery,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    #[display("stays here for {retention}, senders [{}]", senders.keys().format(", "))]
    Queue { retention: Duration, senders: BTreeMap<Address, DirectSender> },
    #[display("stays here for {retention}")]
    Stream { retention: Duration, partition: Option<NonZero<u32>>, size: Option<Size> },
    #[display("lives with {_0}")]
    Forwarded(Id<{ Kind::App }>),
}

impl Delivery {
    pub const fn is_stored(&self) -> bool {
        match self {
            Self::Queue { .. } | Self::Stream { .. } => true,
            Self::Forwarded(_) => false,
        }
    }

    pub fn senders(&self) -> impl Iterator<Item = (&Address, &DirectSender)> { if let Self::Queue { senders, .. } = self { Some(senders) } else { None }.into_iter().flatten() }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, schemars::JsonSchema, zirbana::Rewrite)]
pub struct DirectSender {
    pub role: String,
    pub replicas: usize,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::empty_enums, clippy::empty_structs_with_brackets, reason = "A share decodes from a JSON object, which a unit struct refuses, and Serde derives an enum of its fields")]
fn no_settings<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct NoSettings {}
    NoSettings::deserialize(deserializer).map(|NoSettings {}| ())
}
