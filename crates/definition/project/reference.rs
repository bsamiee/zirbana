use core::{fmt, marker::ConstParamTy, num::NonZero, str::FromStr};

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{NEVec, NonEmptyIterator};
use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use uuid::Uuid;

use crate::errors::{InvalidValue, prefixed};
use crate::names::{Domain, Key, Label, NAME, Name, domain};
use crate::schema::{Annotation, record};

// --- [VALUES] --------------------------------------------------------------------------

pub const LOCAL: &str = "local";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ADDRESSES]

macro_rules! segments {
    (named { $($named:ident($value:ty)),+ $(,)? } single { $($single:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, strum::EnumDiscriminants, strum::EnumTryAs)]
        #[strum_discriminants(name(Kind), derive(PartialOrd, Ord, Hash, ConstParamTy, strum::Display, strum::EnumString), strum(serialize_all = "kebab-case"))]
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
        Backend(Name), Environment(Name), Machine(Name), Disk(Name), Snapshot(Name), Address(Name), Image(Name),
        Network(Name), Subnet(IpNet), Peering(Name),
        Instance(Name), Container(Name), Daemon(Name), Volume(Name), Zone(Domain), Route(Domain), Order(Uuid),
    }
    single { Ingress, Forwarding, Gateway, RouteTable, Attachment, Filesystem, Tunnel, Runtime, Services, Daemons, Artifacts, Backup, Release }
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
    pub fn root(&self) -> &Segment { self.0.first() }

    #[must_use]
    pub fn join(&self, below: impl IntoIterator<Item = Segment>) -> Self { Self(self.0.nonempty_iter().cloned().chain(below).collect()) }

    #[must_use]
    pub fn child(&self, segment: Segment) -> Self { self.join([segment]) }

    #[must_use]
    pub fn peering(local: &Name, peer: &Name) -> Self { Self::from(Segment::Network(local.min(peer).clone())).child(Segment::Peering(local.max(peer).clone())) }

    #[must_use]
    pub fn parent(&self) -> Option<Self> { self.segments().split_last().and_then(|(_, above)| NEVec::try_from_slice(above)).map(Self) }

    #[must_use]
    pub fn contains(&self, other: &Self) -> bool { other.segments().starts_with(self.segments()) }

    #[must_use]
    pub fn moved(&self, from: &Self, to: &Self) -> Option<Self> { self.segments().strip_prefix(from.segments()).map(|below| to.join(below.iter().cloned())) }
}

impl From<Segment> for Address {
    fn from(value: Segment) -> Self { Self(NEVec::new(value)) }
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

// --- [IDENTITIES]

impl Kind {
    #[must_use]
    pub const fn reserved(self) -> Option<&'static str> {
        match self {
            Self::Environment => Some(LOCAL),
            _ => None,
        }
    }

    pub(crate) const fn spans_environments(self) -> bool { matches!(self, Self::App | Self::Environment | Self::Machine) }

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

identified!(App, Environment, Machine, Disk, Snapshot, Address, Image, Network, Instance, Container, Daemon, Volume);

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
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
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

// --- [RECORDED_OBJECTS]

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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, derive_more::From)]
#[schemars(with = "String", description = "Object that supplies values: an address of this backend, or one another environment grants, written `<backend>/<environment>/<address>@<revision>`.")]
pub enum Producer {
    Declared(Address),
    Recorded(RecordedAddress),
}

impl FromStr for Producer {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once('/') {
            Some((first, _)) if !first.contains(':') => s.parse().map(Self::Recorded),
            _ => s.parse().map(Self::Declared),
        }
    }
}

#[record(Default, PartialOrd, Ord)]
pub struct ResourceOptions {
    #[schemars(description = "Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<Address> = Vec::new(),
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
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
