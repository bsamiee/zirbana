use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::{fmt, iter, marker::ConstParamTy, num::NonZero, str::FromStr};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use http::uri::PathAndQuery;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeSet, NEVec, NonEmptyIterator};
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Number;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Url;
use uuid::Uuid;
use zirbana_costs::rates::Rate;
use zirbana_jobs::{Cron, MissedTimes};
use zirbana_monitoring::alerts::{Rule, Severity};
use zirbana_monitoring::thresholds::Threshold;
use zirbana_postgres::hazards::HazardKind;
use zirbana_rollouts::{autoscaling::Policy, rollout::Strategy};
use zirbana_service_manager::supervision::{Attempts, Limits, Logs, OnChange, Reload, Restart, Scope, ServiceReload, Start, Stop};
use zirbana_telemetry::Protocol;

use crate::errors::{InvalidValue, Site, prefixed};
use crate::names::{ContainerVariable, Domain, Email, Folder, HeaderName, Host, Hostname, Key, Label, NAME, Name, Platform, PrivateText, RoutePath, TailscaleTag, UserName, VariableName, domain};
use crate::quantities::{ComputeUnits, Cpus, Days, Duration, Interval, Size};
use crate::schema::{Annotation, record};

// --- [VALUES] --------------------------------------------------------------------------

pub const LOCAL: &str = "local";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ADDRESSES]

macro_rules! segments {
    (named { $($named:ident($value:ty)),+ $(,)? } single { $($single:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, strum::EnumDiscriminants, strum::EnumTryAs)]
        #[strum_discriminants(name(Kind), derive(PartialOrd, Ord, Hash, ConstParamTy, strum::Display, strum::EnumString, strum::VariantArray), strum(serialize_all = "kebab-case"))]
        pub enum Segment { $($named($value),)+ $($single),+ }

        impl Segment {
            #[must_use]
            pub fn name(&self) -> Option<&dyn fmt::Display> {
                match self {
                    $(Self::$named(value) => Some(value),)+
                    $(Self::$single)|+ => None,
                }
            }
        }

        impl FromStr for Segment {
            type Err = InvalidValue;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let (kind, value) = s.split_once(':').map_or((s, None), |(kind, value)| (kind, Some(value)));
                match (kind.parse::<Kind>(), value) {
                    $((Ok(Kind::$named), Some(value)) => value.parse().map(Self::$named).map_err(|reason| InvalidValue::new(format!("an address of kind `{kind}`: {reason}"), s)),)+
                    $((Ok(Kind::$single), None) => Ok(Self::$single),)+
                    (Err(_), Some(_)) => Err(InvalidValue::new(format!("an address, as no kind is called `{kind}`"), s)),
                    _ => Err(InvalidValue::new(ADDRESS, s)),
                }
            }
        }
    };
}

const ADDRESS: &str = "an address: `<kind>:<name>` parts joined by `/`, such as `app:shop/database:db`";

segments! {
    named {
        App(Name), Process(Name), Replica(NonZero<usize>),
        Database(Key), Cache(Key), Kv(Key), Stream(Key), Identity(Key), Setting(Key), Bucket(Label), Queue(Label),
        Backend(Name), Environment(Name), Machine(Name), MachinePool(Name), Cluster(Name), Disk(Name), Snapshot(Name), Address(Name), Image(Name),
        Network(Name), Subnet(IpNet), Peering(Name), Mesh(Uuid),
        Instance(Name), Container(Name), Daemon(Name), Volume(Name), SharedFilesystem(Name), Zone(Domain), Route(Hostname), Order(Uuid), Plan(Uuid),
    }
    single { Ingress, Forwarding, Gateway, RouteTable, Certificate, Attachment, Filesystem, Tunnel, Runtime, Services, Daemons, Artifacts, Backup, Release, Operation }
}

impl fmt::Display for Segment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}{}", Kind::from(self), prefixed(":", self.name())) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(with = "String", description = "Logical address of a declaration or of what an environment records for it, such as `app:shop/database:db` or `network:main/subnet:10.0.1.0/24`.")]
#[display("{}", self.segments().iter().format("/"))]
pub struct Address(NEVec<Segment>);

impl Address {
    #[must_use]
    pub fn segments(&self) -> &[Segment] { self.0.as_ref() }

    #[must_use]
    pub fn kind(&self) -> Kind { self.0.last().into() }

    #[must_use]
    pub fn operation(&self) -> Self { Self::from(Segment::Operation).join(self.segments().iter().cloned()) }

    #[must_use]
    pub fn subject(&self) -> Self {
        match self.segments() {
            [Segment::Operation, root, below @ ..] => Self::from(root.clone()).join(below.iter().cloned()),
            _ => self.clone(),
        }
    }

    #[must_use]
    pub fn root(&self) -> &Segment {
        match self.segments() {
            [Segment::Operation, root, ..] => root,
            _ => self.0.first(),
        }
    }

    #[must_use]
    pub fn join(&self, below: impl IntoIterator<Item = Segment>) -> Self { Self(self.0.nonempty_iter().cloned().chain(below).collect()) }

    #[must_use]
    pub fn child(&self, segment: Segment) -> Self { self.join([segment]) }

    #[must_use]
    pub fn peering(local: &Name, peer: &Name) -> Self { Self::from(Segment::Network(local.min(peer).clone())).child(Segment::Peering(local.max(peer).clone())) }

    #[must_use]
    pub fn parent(&self) -> Option<Self> { self.segments().split_last().and_then(|(_, above)| NEVec::try_from_slice(above)).map(Self) }

    pub fn ancestors(&self) -> impl Iterator<Item = Self> + use<> { iter::successors(Some(self.clone()), Self::parent) }

    #[must_use]
    pub fn order(&self) -> Option<(Self, Uuid)> {
        match self.segments() {
            [.., Segment::Order(order)] => Some((self.parent()?, *order)),
            _ => None,
        }
    }

    #[must_use]
    pub fn on_machine(&self) -> (Option<&Name>, &[Segment]) {
        match self.segments() {
            [Segment::Machine(machine), subject @ ..] => (Some(machine), subject),
            subject => (None, subject),
        }
    }

    #[must_use]
    pub fn contains(&self, other: &Self) -> bool {
        other.segments().starts_with(self.segments()) || matches!(other.segments(), [Segment::Operation, subject @ ..] if subject.starts_with(self.segments()))
    }

    pub(crate) fn invalid_alias(&self, former: &Self) -> Option<String> {
        let form = |address: &Self| match address.segments() {
            [Segment::App(_), shared @ (Segment::Bucket(_) | Segment::Queue(_))] => vec![Kind::from(shared)],
            segments => segments.iter().map(Kind::from).collect(),
        };
        match self.kind() {
            Kind::Zone => Some("a zone is found by its domain, so another domain is another zone".to_owned()),
            _ if former == self => Some(format!("`{self}` is the address it has now")),
            kind => (form(former) != form(self)).then(|| format!("`{former}` is no address of the kind {kind}, which is written like `{self}`")),
        }
    }
}

impl From<Segment> for Address {
    fn from(value: Segment) -> Self { Self(NEVec::new(value)) }
}

impl<Owner> Rewrite<Owner> for Address {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { rewriter.address(self) }
}

impl FromStr for Address {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parts = s.split('/').collect_vec();
        let is_prefix_length = |_: &&str, part: &&str| part.bytes().all(|byte| byte.is_ascii_digit());
        let segments = parts.chunk_by(is_prefix_length).map(|part| part.join("/").parse()).collect::<Result<_, _>>()?;
        NEVec::try_from_vec(segments).map(Self).ok_or_else(|| InvalidValue::new(ADDRESS, s))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema, derive_more::Deref, derive_more::Display, derive_more::From, derive_more::FromStr)]
#[from(forward)]
#[schemars(with = "Address", inline)]
#[serde(transparent)]
pub struct FormerAddress(pub Address);

// --- [RENAMES]

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Renames {
    aliases: BTreeMap<Address, Option<Address>>,
}

impl Renames {
    pub(crate) fn new<'address>(declared: impl IntoIterator<Item = (&'address Address, &'address [FormerAddress])>) -> Self {
        let declared = declared.into_iter().collect_vec();
        let aliases = declared.iter().flat_map(|&(current, former)| former.iter().map(move |former| (former, current)));
        let mut renames = Self::default();
        for (former, current) in aliases.sorted_by_key(|(former, _)| former.segments().len()) {
            let address = renames.rewrite_ancestors(former);
            if current.invalid_alias(former).is_some() || address != *current && declared.iter().any(|(declared, _)| **declared == address) {
                renames.aliases.insert(address, None);
            } else if address != *current {
                renames.aliases.entry(address).and_modify(|held| *held = held.take().filter(|target| target == current)).or_insert_with(|| Some(current.clone()));
            }
        }
        renames
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool { self.aliases.is_empty() }

    #[must_use]
    pub fn affects(&self, kinds: &[Kind]) -> bool { self.aliases.keys().any(|address| kinds.contains(&address.kind())) }

    #[must_use]
    pub fn conflict(&self) -> Option<&Address> { self.aliases.iter().find_map(|(former, target)| target.as_ref().is_none_or(|current| self.current(current) != *current).then_some(former)) }

    #[must_use]
    pub fn current(&self, recorded: &Address) -> Address { Renaming { renames: self, .. }.current(recorded) }

    #[must_use]
    pub fn changes_owner(&self, former: &Address) -> bool {
        let app = |address: &Address| matches!(address.root(), Segment::App(_)).then(|| Address::from(address.root().clone()));
        app(&self.current(former)) != app(former).map(|app| self.current(&app))
    }

    pub fn apply<T>(&self, change: impl FnOnce(&mut Renaming<'_>) -> T) -> Result<(T, BTreeMap<Address, Address>), Collision> {
        let mut renaming = Renaming { renames: self, .. };
        let changed = change(&mut renaming);
        renaming.collision.map_or(Ok((changed, renaming.moves)), Err)
    }

    pub(crate) fn rewrite_ancestors(&self, address: &Address) -> Address { Renaming { renames: self, .. }.relocated(address) }
}

#[derive(Debug)]
pub struct Renaming<'renames> {
    renames: &'renames Renames,
    moves: BTreeMap<Address, Address> = BTreeMap::new(),
    collision: Option<Collision> = None,
}

impl Renaming<'_> {
    pub fn current(&mut self, recorded: &Address) -> Address {
        let relocated = self.relocated(recorded);
        let Some(Some(current)) = self.renames.aliases.get(&relocated) else { return relocated };
        self.moves.insert(recorded.clone(), current.clone());
        current.clone()
    }

    fn relocated(&mut self, address: &Address) -> Address {
        let Some(parent) = address.parent() else { return address.clone() };
        let current = self.current(&parent);
        match (current.root(), address.segments()) {
            (_, [Segment::Operation, ..]) => self.current(&address.subject()).operation(),
            (_, [.., target @ (Segment::Machine(_) | Segment::Cluster(_))]) => current.join(self.current(&target.clone().into()).segments().iter().cloned()),
            (Segment::Network(local), [_, Segment::Peering(peer)]) => Address::peering(local, Rewrite::<Definition>::rewritten(Id::<{ Kind::Network }> { name: peer.clone() }, self).name()),
            _ => current.child(address.0.last().clone()),
        }
    }
}

impl Rewriter for Renaming<'_> {
    fn address(&mut self, address: Address) -> Address { self.current(&address) }

    fn changes_owner(&self, former: &Address) -> bool { self.renames.changes_owner(former) }

    fn collided(&mut self, key: &impl fmt::Display) { _ = self.collision.get_or_insert_with(|| Collision { key: key.to_string() }); }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{key}` would hold two records after the rename")]
pub struct Collision {
    pub key: String,
}

// --- [REWRITES]

#[derive(Debug)]
pub struct Definition;

#[diagnostic::on_unimplemented(
    message = "`{Self}` does not say which addresses and private values it holds",
    note = "derive `Rewrite` for a type with fields, and list one that holds neither in `Rewrite!`",
    note = "a name that follows its declaration is an `Id`, and one that stays as it was recorded a `RecordedName`"
)]
pub trait Rewrite<Owner = Definition>: Sized {
    #[must_use]
    fn rewritten(self, _: &mut impl Rewriter) -> Self { self }
}

pub trait Rewriter {
    fn address(&mut self, address: Address) -> Address { address }

    fn text(&mut self, text: String) -> String { text }

    fn url(&mut self, url: Url) -> Url { url }

    fn private(&mut self, text: String) -> String { text }

    fn changes_owner(&self, _: &Address) -> bool { false }

    fn collided(&mut self, _: &impl fmt::Display) {}
}

#[macro_export]
macro_rules! Rewrite {
    derive() ($($item:tt)+) => { $crate::Rewrite! { @derived [Owner,] Owner, $crate::reference::Definition; $($item)+ } };
    (@derived [$($generic:tt)*] $owner:ty, $fields:ty; $(#[$attr:meta])* $vis:vis struct $name:ident $(<$($param:ident $(= $argument:ty)?),+ $(,)?>)?
        $(($(#[$part:meta])* $shown:vis $item:ty $(,)?))? $({ $($(#[$rule:meta])* $seen:vis $field:ident: $type:ty $(= $default:expr)?),* $(,)? })? $(;)?
    ) => {
        #[automatically_derived]
        impl<$($generic)* $($($param: $crate::reference::Rewrite<$fields>),+)?> $crate::reference::Rewrite<$owner> for $name $(<$($param),+>)? {
            fn rewritten(self, rewriter: &mut impl $crate::reference::Rewriter) -> Self {
                let Self $((${ignore($item)} value))? $({ $($field),* })? = self;
                Self $((<$item as $crate::reference::Rewrite<$fields>>::rewritten(value, rewriter)))? $({ $($field: <$type as $crate::reference::Rewrite<$fields>>::rewritten($field, rewriter)),* })?
            }
        }
    };
    (@derived [$($generic:tt)*] $owner:ty, $fields:ty; $(#[$attr:meta])* $vis:vis enum $name:ident $(<$($param:ident $(= $argument:ty)?),+ $(,)?>)? {
        $($(#[$mark:meta])* $case:ident $(($(#[$part:meta])* $item:ty $(,)?))? $({ $($(#[$rule:meta])* $field:ident: $type:ty $(= $default:expr)?),* $(,)? })? $(= $discriminant:expr)?),* $(,)?
    }) => {
        #[automatically_derived]
        impl<$($generic)* $($($param: $crate::reference::Rewrite<$fields>),+)?> $crate::reference::Rewrite<$owner> for $name $(<$($param),+>)? {
            fn rewritten(self, rewriter: &mut impl $crate::reference::Rewriter) -> Self {
                match self {
                    $(Self::$case $((${ignore($item)} value))? $({ $($field),* })? => Self::$case
                        $((<$item as $crate::reference::Rewrite<$fields>>::rewritten(value, rewriter)))?
                        $({ $($field: <$type as $crate::reference::Rewrite<$fields>>::rewritten($field, rewriter)),* })?,)*
                }
            }
        }
    };
    ($owner:ty; $($item:tt)+) => { $crate::Rewrite! { @derived [] $owner, $owner; $($item)+ } };
    ($owner:ty: $($type:ty),+ $(,)?) => { $(impl $crate::reference::Rewrite<$owner> for $type {})+ };
    ($($type:ty),+ $(,)?) => { $(impl<Owner> $crate::reference::Rewrite<Owner> for $type {})+ };
}

// --- [IDENTITIES]

impl Kind {
    #[must_use]
    pub const fn reserved(self) -> Option<&'static str> {
        match self {
            Self::Environment => Some(LOCAL),
            _ => None,
        }
    }

    pub(crate) const fn spans_environments(self) -> bool { matches!(self, Self::App | Self::Environment | Self::Machine | Self::MachinePool) }

    fn named(self, identity: &str) -> Result<&str, InvalidValue> {
        let name = identity.split_once(':').filter(|(kind, _)| kind.parse::<Self>() == Ok(self)).map(|(_, name)| name);
        name.ok_or_else(|| self.refused(identity))
    }

    fn refused(self, found: impl Into<String>) -> InvalidValue { InvalidValue::new(format!("an identity written `{self}:<name>`{}", self.exception()), found) }

    const fn extent(self) -> &'static str { if self.spans_environments() { "the backend" } else { "its environment" } }

    fn exception(self) -> impl fmt::Display { prefixed(" other than ", self.reserved().map(|word| format!("`{word}`"))) }
}

macro_rules! field {
    ($type:ty, $field:ident) => {{
        _ = core::mem::offset_of!($type, $field);
        stringify!($field)
    }};
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(description = format!("Unique {KIND} name within {}{}. The document writes it as `{KIND}:<name>`.", KIND.extent(), KIND.exception()))]
#[schemars(with = "String", rename = "Id_{KIND}", transform = Annotation::Kind { word: &KIND.to_string(), part: field!(Self, name) })]
#[schemars(extend("pattern" = format!("^{KIND}:{}{NAME}$", prefixed("", KIND.reserved().map(|word| format!("(?!{word}$)")))), "maxLength" = KIND.to_string().len() + 64))]
#[display("{KIND}:{name}")]
pub struct Id<const KIND: Kind> {
    name: Name,
}

impl<const KIND: Kind> Id<KIND> {
    #[must_use]
    pub const fn name(&self) -> &Name { &self.name }

    pub fn parse_name(name: &str) -> Result<Self, InvalidValue> { Name::try_new(name).and_then(Self::try_from) }
}

impl<const KIND: Kind> core::borrow::Borrow<Name> for Id<KIND> {
    fn borrow(&self) -> &Name { self.name() }
}

impl<const KIND: Kind> TryFrom<Name> for Id<KIND> {
    type Error = InvalidValue;

    fn try_from(value: Name) -> Result<Self, Self::Error> {
        match KIND.reserved() {
            Some(word) if value.as_ref() == word => Err(KIND.refused(format!("{KIND}:{value}"))),
            Some(_) | None => Ok(Self { name: value }),
        }
    }
}

impl<const KIND: Kind> From<Id<KIND>> for Name {
    fn from(id: Id<KIND>) -> Self { id.name }
}

impl<const KIND: Kind> FromStr for Id<KIND> {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> { KIND.named(s).and_then(Self::parse_name) }
}

impl<Owner, const KIND: Kind> Rewrite<Owner> for Id<KIND>
where
    for<'id> Address: From<&'id Self>,
    for<'address> Self: TryFrom<&'address Address, Error = InvalidValue>,
{
    #[expect(clippy::expect_used, reason = "A rewriter gives back an address of the same kind")]
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { Self::try_from(&rewriter.address(Address::from(&self))).expect("an address of the same kind") }
}

macro_rules! identified {
    ($($kind:ident),+ $(,)?) => {$(
        impl From<&Id<{ Kind::$kind }>> for Address {
            fn from(value: &Id<{ Kind::$kind }>) -> Self { Segment::$kind(value.name().clone()).into() }
        }

        impl TryFrom<&Address> for Id<{ Kind::$kind }> {
            type Error = InvalidValue;

            fn try_from(value: &Address) -> Result<Self, Self::Error> {
                match value.segments() {
                    [Segment::$kind(name)] => name.clone().try_into(),
                    _ => Err(Kind::$kind.refused(value.to_string())),
                }
            }
        }
    )+};
}

identified!(App, Environment, Machine, MachinePool, Cluster, Disk, Snapshot, Address, Image, Network, Instance, Container, Daemon, Volume, SharedFilesystem);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(description = "Domain of the zone. The document writes it as `zone:<domain>`.")]
#[schemars(with = "String", transform = Annotation::Kind { word: &Kind::Zone.to_string(), part: field!(Self, domain) })]
#[schemars(extend("pattern" = format!(r"^{}:(?!(?:.*\.)?[0-9]+$){}$", Kind::Zone, domain()), "maxLength" = Kind::Zone.to_string().len() + 254))]
#[display("{}:{domain}", Kind::Zone)]
pub struct ZoneId {
    domain: Domain,
}

impl ZoneId {
    #[must_use]
    pub const fn domain(&self) -> &Domain { &self.domain }
}

impl TryFrom<Domain> for ZoneId {
    type Error = InvalidValue;

    fn try_from(value: Domain) -> Result<Self, Self::Error> {
        match value.as_ref().rsplit('.').next() {
            Some(last) if last.bytes().all(|byte| byte.is_ascii_digit()) =>
                Err(InvalidValue::new("the domain of a zone, such as `example.com`, whose last label is never a number", value.to_string())),
            Some(_) | None => Ok(Self { domain: value }),
        }
    }
}

impl FromStr for ZoneId {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> { Kind::Zone.named(s).and_then(Domain::try_new).and_then(Self::try_from) }
}

impl From<&ZoneId> for Address {
    fn from(value: &ZoneId) -> Self { Segment::Zone(value.domain.clone()).into() }
}

#[expect(clippy::module_name_repetitions, reason = "`Process` is the process itself")]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, crate::Rewrite)]
#[schemars(with = "String", description = "Address of an app's process, such as `app:shop/process:web`.", transform = Annotation::Reference(vec!["process"]))]
#[display("{app}/{}:{process}", Kind::Process)]
pub struct ProcessReference {
    pub app: Id<{ Kind::App }>,
    pub process: Name,
}

impl ProcessReference {
    #[must_use]
    pub fn hostname(&self) -> impl fmt::Display + '_ { fmt::from_fn(|out| write!(out, "{}.{}", self.app.name(), self.process)) }
}

impl FromStr for ProcessReference {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> { Self::try_from(&s.parse::<Address>()?) }
}

impl TryFrom<&Address> for ProcessReference {
    type Error = InvalidValue;

    fn try_from(value: &Address) -> Result<Self, Self::Error> {
        match value.segments() {
            [Segment::App(app), Segment::Process(process)] => Ok(Self { app: Id::try_from(app.clone())?, process: process.clone() }),
            _ => Err(InvalidValue::new("an app's process, such as `app:shop/process:web`", value.to_string())),
        }
    }
}

impl From<&ProcessReference> for Address {
    fn from(value: &ProcessReference) -> Self { Self::from(&value.app).child(Segment::Process(value.process.clone())) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, derive_more::From, strum::EnumTryAs, crate::Rewrite)]
#[schemars(untagged, inline)]
pub enum ComputeTarget {
    Machine(Id<{ Kind::Machine }>),
    Cluster(Id<{ Kind::Cluster }>),
}

impl FromStr for ComputeTarget {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> { Self::try_from(&s.parse::<Address>()?) }
}

impl TryFrom<&Address> for ComputeTarget {
    type Error = InvalidValue;

    fn try_from(value: &Address) -> Result<Self, Self::Error> {
        match value.segments() {
            [Segment::Machine(_)] => Id::try_from(value).map(Self::Machine),
            [Segment::Cluster(_)] => Id::try_from(value).map(Self::Cluster),
            _ => Err(InvalidValue::new("a machine or a cluster, such as `machine:web`", value.to_string())),
        }
    }
}

impl From<&ComputeTarget> for Address {
    fn from(value: &ComputeTarget) -> Self {
        match value {
            ComputeTarget::Machine(machine) => machine.into(),
            ComputeTarget::Cluster(cluster) => cluster.into(),
        }
    }
}

// --- [RECORDED_OBJECTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema, derive_more::Deref, derive_more::Display, derive_more::From, derive_more::FromStr)]
#[schemars(with = "Name", inline)]
#[serde(transparent)]
pub struct RecordedName(pub Name);

impl core::borrow::Borrow<Name> for RecordedName {
    fn borrow(&self) -> &Name { &self.0 }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(with = "String", description = "Environment of a backend, such as `shop/production`.")]
#[display("{backend}/{}", environment.name())]
pub struct EnvironmentAddress {
    pub backend: Name,
    pub environment: Id<{ Kind::Environment }>,
}

impl FromStr for EnvironmentAddress {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (backend, environment) = s.split_once('/').ok_or_else(|| InvalidValue::new("an environment of a backend, written `<backend>/<environment>`", s))?;
        Ok(Self { backend: backend.parse()?, environment: Id::parse_name(environment)? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(
    with = "String",
    transform = crate::grant::recorded(),
    description = "Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. \
    The revision after `@` names what you reviewed. A plan prints it for an address without one."
)]
#[display("{producer}/{address}{}", prefixed("@", *revision))]
pub struct RecordedAddress {
    pub producer: EnvironmentAddress,
    pub address: Address,
    pub revision: Option<Uuid>,
}

impl FromStr for RecordedAddress {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let unread = || InvalidValue::new("an object of another backend, written `<backend>/<environment>/<address>@<revision>`", s);
        let (place, revision) = s.rsplit_once('@').map_or((s, None), |(place, revision)| (place, Some(revision)));
        let [backend, environment, address] = place.splitn(3, '/').collect_array().ok_or_else(unread)?;
        let producer = EnvironmentAddress { backend: backend.parse()?, environment: Id::parse_name(environment)? };
        Ok(Self { producer, address: address.parse()?, revision: revision.map(str::parse).transpose().map_err(|_| unread())? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, derive_more::From, crate::Rewrite)]
#[schemars(with = "String", description = "Object that supplies values: an address of this backend, or one another environment grants, written `<backend>/<environment>/<address>@<revision>`.")]
pub enum Producer {
    Declared(Address),
    Recorded(RecordedAddress),
}

impl FromStr for Producer {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let has_backend = || s.split_once('/').is_some_and(|(first, _)| !first.contains(':'));
        match (s.parse::<RecordedAddress>(), s.parse::<Address>()) {
            (Ok(recorded), declared) if declared.is_err() || recorded.address.root().name().is_some() => Ok(Self::Recorded(recorded)),
            (_, Ok(address)) => Ok(Self::Declared(address)),
            (Err(invalid), Err(_)) if has_backend() => Err(invalid),
            (_, Err(invalid)) => Err(invalid),
        }
    }
}

#[record(Default, PartialOrd, Ord)]
pub struct ResourceOptions {
    #[schemars(description = "Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.", with = "Vec<Address>")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<FormerAddress> = Vec::new(),
    #[schemars(description = "Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.")]
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub protect: bool = false,
}

#[record(Default, PartialOrd, Ord)]
#[serde(try_from = "NativeIdentity", into = "NativeIdentity")]
pub enum Origin {
    #[default]
    Create,
    Existing(String),
    Adopt(Adoption),
}

impl Origin {
    #[must_use]
    pub fn observing(&self) -> Self { self.id().map_or(Self::Create, |id| Self::Existing(id.to_owned())) }

    #[must_use]
    pub const fn id(&self) -> Option<&str> {
        match self {
            Self::Create => None,
            Self::Existing(id) | Self::Adopt(Adoption { id, .. }) => Some(id.as_str()),
        }
    }

    #[must_use]
    pub const fn mark(&self) -> Option<Uuid> { if let Self::Adopt(Adoption { mark, .. }) = self { *mark } else { None } }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, crate::Rewrite)]
pub struct Adoption {
    pub id: String,
    pub mark: Option<Uuid> = None,
}

#[record]
struct NativeIdentity {
    #[schemars(description = "Native ID of an object to read. The engine uses it and never changes or removes it.", length(min = 1))]
    existing: Option<String> = None,
    #[schemars(description = "Native ID of an existing object to take over. The engine then manages it as one it created.", length(min = 1))]
    adopt: Option<String> = None,
    #[schemars(description = "UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.")]
    mark: Option<Uuid> = None,
}

impl TryFrom<NativeIdentity> for Origin {
    type Error = InvalidValue;

    fn try_from(NativeIdentity { existing, adopt, mark }: NativeIdentity) -> Result<Self, Self::Error> {
        match (existing, adopt, mark) {
            (None, None, None) => Ok(Self::Create),
            (Some(id), None, None) if !id.is_empty() => Ok(Self::Existing(id)),
            (None, Some(id), mark) if !id.is_empty() => Ok(Self::Adopt(Adoption { id, mark })),
            (Some(_), Some(_), _) => Err(InvalidValue::withheld("one native ID, as `existing` to read the object or as `adopt` to take it over")),
            (_, None, Some(_)) => Err(InvalidValue::withheld("the native ID of the object as `adopt` beside its `mark`")),
            (Some(_), None, None) | (None, Some(_), _) => Err(InvalidValue::withheld("the native ID of an existing object")),
        }
    }
}

impl From<Origin> for NativeIdentity {
    fn from(value: Origin) -> Self {
        match value {
            Origin::Create => Self { .. },
            Origin::Existing(id) => Self { existing: Some(id), .. },
            Origin::Adopt(Adoption { id, mark }) => Self { adopt: Some(id), mark, .. },
        }
    }
}

// --- [DECLARATIONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration<'document> {
    pub address: Address,
    pub at: Site,
    pub options: Option<&'document ResourceOptions>,
    pub origin: &'document Origin,
}

impl<'document> Declaration<'document> {
    pub(crate) const fn new(address: Address, at: Site) -> Self { Self { address, at, options: None, origin: &Origin::Create } }

    pub(crate) fn managed(self, origin: &'document Origin, options: &'document ResourceOptions) -> Self { Self { options: Some(options), origin, ..self } }

    pub(crate) fn aliases(&self) -> &'document [FormerAddress] { self.options.map_or(&[], |options| &options.aliases) }

    pub(crate) fn renaming(&self) -> (&Address, &[FormerAddress]) { (&self.address, self.aliases()) }

    #[must_use]
    pub fn is_protected(&self) -> bool { self.options.is_some_and(|options| options.protect) }
}

macro_rules! declared {
    ($scope:expr, $root:expr, $($list:ident),+ $(,)?) => {
        core::iter::empty()$(.chain({
            let rows = $root.rows(&heck::AsLowerCamelCase(stringify!($list)).to_string(), &$scope.$list);
            rows.map(|(at, item)| $crate::reference::Declaration::new($crate::reference::Address::from(&item.id), at).managed(&item.origin, &item.options))
        }))+
    };
}

pub(crate) use declared;

#[derive(Debug)]
pub(crate) struct DeclarationIndex<'document, K, T>(BTreeMap<&'document K, Option<&'document T>>);

impl<'document, K: Ord + fmt::Display, T> DeclarationIndex<'document, K, T> {
    pub(crate) fn new(rows: &'document [T], identity: impl Fn(&'document T) -> &'document K) -> Self {
        let mut declarations = BTreeMap::new();
        for row in rows {
            declarations.entry(identity(row)).and_modify(|entry| *entry = None).or_insert(Some(row));
        }
        Self(declarations)
    }

    pub(crate) fn find(&self, key: &K) -> Result<Option<&'document T>, String> { self.0.get(key).copied().ok_or_else(|| format!("`{key}` is not declared")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COLLECTIONS]

impl<Owner, T: Rewrite<Owner>> Rewrite<Owner> for Option<T> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { self.map(|value| value.rewritten(rewriter)) }
}

impl<Owner, T: Rewrite<Owner>> Rewrite<Owner> for Box<T> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { Self::new((*self).rewritten(rewriter)) }
}

impl<Owner, T: Rewrite<Owner> + Clone> Rewrite<Owner> for Arc<[T]> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { self.iter().cloned().map(|value| value.rewritten(rewriter)).collect() }
}

impl<Owner, T: Rewrite<Owner>> Rewrite<Owner> for Vec<T> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { self.into_iter().map(|value| value.rewritten(rewriter)).collect() }
}

impl<Owner, T: Rewrite<Owner>> Rewrite<Owner> for NEVec<T> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { self.into_nonempty_iter().map(|value| value.rewritten(rewriter)).collect() }
}

impl<Owner, T: Rewrite<Owner> + Ord> Rewrite<Owner> for BTreeSet<T> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { self.into_iter().map(|value| value.rewritten(rewriter)).collect() }
}

impl<Owner, T: Rewrite<Owner> + Ord> Rewrite<Owner> for NEBTreeSet<T> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { self.into_nonempty_iter().map(|value| value.rewritten(rewriter)).collect() }
}

impl<Owner, K: Rewrite<Owner> + Ord + fmt::Display, V: Rewrite<Owner>> Rewrite<Owner> for BTreeMap<K, V> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self {
        self.into_iter().fold(Self::new(), |mut rewritten, (key, value)| {
            rewritten.try_insert(key.rewritten(rewriter), value.rewritten(rewriter)).err().into_iter().for_each(|occupied| rewriter.collided(occupied.entry.key()));
            rewritten
        })
    }
}

// --- [TEXT]

impl<Owner> Rewrite<Owner> for String {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { rewriter.text(self) }
}

impl<Owner> Rewrite<Owner> for Url {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { rewriter.url(self) }
}

impl<Owner> Rewrite<Owner> for PrivateText {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { rewriter.private(self.into()).into() }
}

// --- [LEAVES]

Rewrite! { Definition: Name }

Rewrite! {
    (), bool, i64, u16, u32, u64, usize, NonZero<u8>, NonZero<u16>, NonZero<u32>, NonZero<u64>, NonZero<usize>, Cow<'static, str>, IpAddr, Ipv4Addr, PathBuf, SocketAddr,
    Decimal, Digest, IpNet, Ipv4Net, Number, PathAndQuery, Reference, Timestamp, Uuid, url::Host,
    Attempts, Cron, HazardKind, Limits<Size>, Logs<Size>, MissedTimes, OnChange, Policy<Duration>, Protocol, Rate, Reload, Restart, Rule<Threshold>, Scope, ServiceReload, Severity, Start,
    Stop<Duration>, Strategy<Duration>,
    ContainerVariable, Domain, Email, Folder, HeaderName, Host, Hostname, Key, Label, Platform, RoutePath, TailscaleTag, UserName, VariableName,
    ComputeUnits, Cpus, Days, Duration, Interval, Size,
    EnvironmentAddress, FormerAddress, RecordedAddress, RecordedName, ZoneId,
}
