use core::fmt;
use core::marker::ConstParamTy;
use core::num::NonZero;
use core::str::FromStr;

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::errors::{InvalidValue, led};
use crate::names::{Domain, Key, Label, NAME, Name, Platform, domain};
use crate::schema::{Annotation, record};

// --- [VALUES] --------------------------------------------------------------------------

pub const LOCAL: &str = "local";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ADDRESSES]

macro_rules! segments {
    (named { $($named:ident($value:ty)),+ $(,)? } single { $($single:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, strum::EnumDiscriminants)]
        #[strum_discriminants(name(Kind), derive(PartialOrd, Ord, Hash, ConstParamTy, derive_more::Display, strum::EnumString))]
        #[strum_discriminants(display(rename_all = "kebab-case"), strum(serialize_all = "kebab-case"))]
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
                    $((Ok(Kind::$named), Some(value)) => value.parse().map(Self::$named).map_err(|reason| InvalidValue::new(format!("the address of a {kind} ({reason})"), s)),)+
                    $((Ok(Kind::$single), None) => Ok(Self::$single),)+
                    _ => Err(InvalidValue::new(ADDRESS, s)),
                }
            }
        }
    };
}

const ADDRESS: &str = "an address: `<kind>:<name>` parts joined by `/`, such as `app:shop/database:db`";

segments! {
    named {
        App(Name), Process(Name), Replica(NonZero<u32>), Artifact(Platform),
        Database(Key), Cache(Key), Kv(Key), Stream(Key), Identity(Key), Setting(Key), Bucket(Label), Queue(Label),
        Environment(Name), Machine(Name), Disk(Name), Snapshot(Name), Address(Name), Image(Name),
        Network(Name), Subnet(IpNet), StaticRoute(IpNet), Peering(Name),
        Instance(Name), Volume(Name), Container(Name), Daemon(Name), Zone(Domain), Route(Domain),
    }
    single { Ingress, Forwarding, Membership, Gateway, RouteTable, Attachment, Tunnel, Runtime, Services, Daemons, Artifacts, Backup, Release }
}

impl fmt::Display for Segment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}{}", Kind::from(self), led(":", self.name())) }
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
    pub fn child(&self, segment: Segment) -> Self {
        let mut segments = self.0.clone();
        segments.push(segment);
        Self(segments)
    }

    #[must_use]
    pub fn parent(&self) -> Option<Self> { self.segments().split_last().and_then(|(_, above)| NEVec::try_from_slice(above)).map(Self) }

    #[must_use]
    pub fn contains(&self, other: &Self) -> bool { other.segments().starts_with(self.segments()) }

    #[must_use]
    pub fn moved(&self, from: &Self, to: &Self) -> Option<Self> {
        self.segments().strip_prefix(from.segments()).map(|rest| rest.iter().cloned().fold(to.clone(), |address, segment| address.child(segment)))
    }
}

impl From<Segment> for Address {
    fn from(value: Segment) -> Self { Self(NEVec::new(value)) }
}

impl FromStr for Address {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parts = s.split('/').collect_vec();
        let continues = |_: &&str, next: &&str| next.split(':').next().is_none_or(|word| word.parse::<Kind>().is_err());
        let segments = parts.chunk_by(continues).map(|part| part.join("/").parse()).collect::<Result<_, _>>()?;
        NEVec::try_from_vec(segments).map(Self).ok_or_else(|| InvalidValue::new(ADDRESS, s))
    }
}

// --- [IDENTITIES]

impl Kind {
    pub(crate) const fn spans_environments(self) -> bool { matches!(self, Self::App | Self::Environment | Self::Machine) }
}

macro_rules! field {
    ($type:ty, $field:ident) => {{
        _ = core::mem::offset_of!($type, $field);
        stringify!($field)
    }};
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(description = format!("Unique {KIND} name within {}{}. The document writes it as `{KIND}:<name>`.", if KIND.spans_environments() { "the backend" } else { "its environment" }, led(" other than ", reserved(KIND).map(|word| format!("`{word}`")))))]
#[schemars(with = "String", rename = "Id_{KIND}", transform = Annotation::Kind { word: &KIND.to_string(), part: field!(Self, name) })]
#[schemars(extend("pattern" = format!("^{KIND}:{}{}$", reserved(KIND).into_iter().format_with("", |word, write| write(&format_args!("(?!{word}$)"))), NAME), "maxLength" = KIND.to_string().len() + 64))]
#[display("{KIND}:{name}")]
pub struct Id<const KIND: Kind> {
    name: Name,
}

impl<const KIND: Kind> Id<KIND> {
    #[must_use]
    pub const fn name(&self) -> &Name { &self.name }

    pub fn parse_name(name: &str) -> Result<Self, InvalidValue> { Name::try_new(name).and_then(Self::try_from) }
}

impl<const KIND: Kind> AsRef<Name> for Id<KIND> {
    fn as_ref(&self) -> &Name { self.name() }
}

impl<const KIND: Kind> core::borrow::Borrow<Name> for Id<KIND> {
    fn borrow(&self) -> &Name { self.name() }
}

impl<const KIND: Kind> TryFrom<Name> for Id<KIND> {
    type Error = InvalidValue;

    fn try_from(value: Name) -> Result<Self, Self::Error> {
        match reserved(KIND) {
            Some(word) if value.as_ref() == word => Err(unidentified(KIND, format!("{KIND}:{value}"))),
            Some(_) | None => Ok(Self { name: value }),
        }
    }
}

impl<const KIND: Kind> From<Id<KIND>> for Name {
    fn from(id: Id<KIND>) -> Self { id.name }
}

impl<const KIND: Kind> FromStr for Id<KIND> {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once(':').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            Some((Ok(kind), name)) if kind == KIND => Self::parse_name(name),
            Some((Ok(_) | Err(_), _)) | None => Err(unidentified(KIND, s)),
        }
    }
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
                    _ => Err(unidentified(Kind::$kind, value.to_string())),
                }
            }
        }
    )+};
}

identified!(App, Environment, Machine, Disk, Snapshot, Address, Image, Network, Instance, Volume, Container, Daemon);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(description = "Domain of the zone. The document writes it as `zone:<domain>`.")]
#[schemars(with = "String", extend("pattern" = format!("^zone:{}$", domain())), transform = Annotation::Kind { word: "zone", part: field!(Self, domain) })]
#[display("zone:{domain}")]
pub struct ZoneId {
    pub domain: Domain,
}

impl FromStr for ZoneId {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.strip_prefix("zone:").and_then(|domain| Domain::try_new(domain).ok()).map(|domain| Self { domain }).ok_or_else(|| InvalidValue::new("a zone: `zone:` and a domain", s))
    }
}

impl From<&ZoneId> for Address {
    fn from(value: &ZoneId) -> Self { Segment::Zone(value.domain.clone()).into() }
}

#[expect(clippy::module_name_repetitions, reason = "`Process` is the process itself")]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(with = "String", description = "Address of an app's process, such as `app:shop/process:web`.", transform = Annotation::Reference(vec!["process"]))]
#[display("{app}/process:{process}")]
pub struct ProcessReference {
    pub app: Id<{ Kind::App }>,
    pub process: Name,
}

impl ProcessReference {
    #[must_use]
    pub fn hostname(&self) -> impl fmt::Display + '_ { fmt::from_fn(|out| write!(out, "{}.{}", self.app.name(), self.process)) }

    pub fn from_hostname(hostname: &str) -> Result<Self, InvalidValue> {
        let (app, process) = hostname.split_once('.').ok_or_else(|| InvalidValue::new("a process hostname: its app's name, a dot, and its process name", hostname))?;
        Ok(Self { app: Id::parse_name(app)?, process: Name::try_new(process)? })
    }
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
    Adopt(String),
}

impl Origin {
    #[must_use]
    pub const fn id(&self) -> Option<&str> {
        match self {
            Self::Create => None,
            Self::Existing(id) | Self::Adopt(id) => Some(id.as_str()),
        }
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NativeIdentity {
    #[schemars(description = "Native ID of an object to read. The engine uses it and never changes or removes it.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    existing: Option<String>,
    #[schemars(description = "Native ID of an existing object to take over. The engine then manages it as one it created.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    adopt: Option<String>,
}

impl TryFrom<NativeIdentity> for Origin {
    type Error = InvalidValue;

    fn try_from(NativeIdentity { existing, adopt }: NativeIdentity) -> Result<Self, Self::Error> {
        match (existing, adopt) {
            (None, None) => Ok(Self::Create),
            (Some(id), None) if !id.is_empty() => Ok(Self::Existing(id)),
            (None, Some(id)) if !id.is_empty() => Ok(Self::Adopt(id)),
            (Some(id), Some(_)) => Err(InvalidValue::new("one choice: `existing` reads an object, `adopt` takes it over", id)),
            (Some(id), None) | (None, Some(id)) => Err(InvalidValue::new("the native ID of an existing object", id)),
        }
    }
}

impl From<Origin> for NativeIdentity {
    fn from(value: Origin) -> Self {
        match value {
            Origin::Create => Self { existing: None, adopt: None },
            Origin::Existing(id) => Self { existing: Some(id), adopt: None },
            Origin::Adopt(id) => Self { existing: None, adopt: Some(id) },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn reserved(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Environment => Some(LOCAL),
        Kind::App => Some("pg"),
        _ => None,
    }
}

fn unidentified(kind: Kind, found: impl Into<String>) -> InvalidValue { InvalidValue::new(format!("an identity written `{kind}:` and a name{}", led(" other than ", reserved(kind))), found) }
