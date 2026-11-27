use core::borrow::Borrow;
use core::marker::ConstParamTy;
use core::net::{AddrParseError, Ipv6Addr};
use core::num::NonZero;
use core::str::FromStr;
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools as _;
use nutype::nutype;
use schemars::transform::Transform as _;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, IntoDeserializer as _, MapAccess, Unexpected};
use serde::{Deserialize, Serialize};
use serde_with::DeserializeFromStr;

use crate::{Refusal, Role, Rule, Tagged};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ConstParamTy, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub enum Kind {
    App,
    Container,
    Daemon,
    Machine,
    Environment,
    Instance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Generated {
    Password,
    AccessKeyId,
    SecretAccessKey,
    KeyEncryptionKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, derive_more::Display)]
#[schemars(description = "Part a request names by its builder's word, passed uncalled.\n\nAn instance runs one, and a place row places the \
    instance its requests derive. A queue is none, since its share sits on PostgreSQL.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Part {
    #[schemars(description = "PostgreSQL.")]
    Postgres,
    #[schemars(description = "Object storage.")]
    Bucket,
    #[schemars(description = "A cache.")]
    Cache,
    #[schemars(description = "Key-value data kept and never evicted.")]
    Kv,
    #[schemars(description = "A stream.")]
    Stream,
    #[schemars(description = "The environment's directory, which signs its users in.")]
    Identity,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const MIGRATOR: &str = "_owner";
pub const MOVER: &str = "_mover";

const NAME: &str = "(?!.{64})[a-z](?:-?[a-z0-9])*";

const DOMAIN: &str = r"(?!.{254})[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*";

// --- [MODELS] --------------------------------------------------------------------------

// --- [TEXT]

#[nutype(validate(with = named, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Name(String);

fn named(name: &str) -> Result<(), Refusal> {
    match name.as_bytes() {
        [b'a'..=b'z', rest @ ..] if labelled(rest) && !name.contains("--") => Ok(()),
        [] | [_, ..] => Err(Refusal::Value { rule: Rule::Name, found: name.to_owned() }),
    }
}

#[nutype(validate(with = domained, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Domain(String);

fn domained(domain: &str) -> Result<(), Refusal> { dotted(domain).ok_or_else(|| Refusal::Value { rule: Rule::Domain, found: domain.to_owned() }) }

#[nutype(validate(with = hosted, error = Refusal), derive(Debug, Clone, PartialEq, Eq, AsRef, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Host(String);

fn hosted(host: &str) -> Result<(), Refusal> {
    match host.parse::<Ipv6Addr>() {
        Ok(_) => Ok(()),
        Err(AddrParseError { .. }) if dotted(host) => Ok(()),
        Err(AddrParseError { .. }) => Err(Refusal::Value { rule: Rule::Host, found: host.to_owned() }),
    }
}

#[nutype(validate(with = originated, error = Refusal), derive(Debug, Clone, PartialEq, Eq, AsRef, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Origin(String);

fn originated(origin: &str) -> Result<(), Refusal> {
    let scheme = |scheme: &str| matches!(scheme.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', rest @ ..] if rest.iter().all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(byte)));
    let host = |host: &str| match host.strip_prefix('[').and_then(|address| address.strip_suffix(']')) {
        Some(address) => address.parse::<Ipv6Addr>().is_ok(),
        None => dotted(host),
    };
    let port = |digits: &str| digits.bytes().all(|byte| byte.is_ascii_digit()) && digits.parse::<NonZero<u16>>().is_ok();
    let located = |rest: &str| match rest.rsplit_once(':') {
        Some((named, digits)) if port(digits) => host(named),
        Some(_) | None => host(rest),
    };
    (origin == "*" || origin.split_once("://").is_some_and(|(named, rest)| scheme(named) && located(rest))).ok_or_else(|| Refusal::Value { rule: Rule::Origin, found: origin.to_owned() })
}

#[nutype(validate(with = keyed, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Key(String);

fn keyed(key: &str) -> Result<(), Refusal> {
    const SNAKE: &[&str] = &[
        "abstract", "and", "as", "assert", "async", "await", "become", "box", "break", "class", "const", "continue", "crate", "def", "del", "do", "dyn", "elif", "else", "enum", "except", "extern",
        "false", "field", "final", "finally", "fn", "for", "from", "gen", "global", "if", "impl", "import", "in", "is", "lambda", "let", "loop", "macro", "match", "mod", "move", "mut", "nonlocal",
        "not", "or", "override", "pass", "priv", "pub", "raise", "ref", "return", "self", "static", "str", "struct", "super", "trait", "true", "try", "type", "typeof", "unsafe", "unsized", "use",
        "virtual", "where", "while", "with", "yield",
    ];
    const CAMEL: &[&str] = &[
        "CacheValues",
        "Clone",
        "Deconstruct",
        "EqualityContract",
        "Equals",
        "Finalize",
        "Fixtures",
        "GetHashCode",
        "GetType",
        "IdentityClientValues",
        "IdentityValues",
        "KeyValueValues",
        "Keywords",
        "Load",
        "MailValues",
        "MemberwiseClone",
        "ObjectStorageValues",
        "PrintMembers",
        "QueueValues",
        "ReferenceEquals",
        "RelationalDatabaseValues",
        "Resources",
        "ReverseProxyValues",
        "StreamValues",
        "ToString",
    ];
    let spelled = || key != "toJSON" && SNAKE.binary_search(&AsSnakeCase(key).to_string().as_str()).is_err() && CAMEL.binary_search(&AsUpperCamelCase(key).to_string().as_str()).is_err();
    match key.as_bytes() {
        [first, rest @ ..] if first.is_ascii_alphabetic() && rest.iter().all(u8::is_ascii_alphanumeric) && spelled() => Ok(()),
        [] | [_, ..] => Err(Refusal::Value { rule: Rule::Key, found: key.to_owned() }),
    }
}

#[nutype(validate(with = inside, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deref, TryFrom))]
pub struct Folder(PathBuf);

fn inside(folder: &Path) -> Result<(), Refusal> {
    let refused = || Refusal::Value { rule: Rule::Folder, found: folder.display().to_string() };
    folder.components().all(|component| matches!(component, Component::Normal(_) | Component::CurDir)).ok_or_else(refused)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "Name of a variable a program reads: an ASCII letter or `_`, then ASCII letters, digits, and `_`.")]
#[serde(transparent)]
pub struct VariableName(String);

impl FromStr for VariableName {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let named = matches!(s.as_bytes(), [first, rest @ ..] if (first.is_ascii_alphabetic() || *first == b'_') && rest.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_'));
        named.then(|| Self(s.to_owned())).ok_or_else(|| Refusal::Value { rule: Rule::VariableName, found: s.to_owned() })
    }
}

impl AsRef<str> for VariableName {
    fn as_ref(&self) -> &str { &self.0 }
}

impl Borrow<str> for VariableName {
    fn borrow(&self) -> &str { &self.0 }
}

macro_rules! text {
    ($($text:ident $(=> $pattern:expr)?),+ $(,)?) => {$(
        impl JsonSchema for $text {
            fn inline_schema() -> bool { true }

            fn schema_name() -> Cow<'static, str> { stringify!($text).into() }

            fn json_schema(_: &mut SchemaGenerator) -> Schema { json_schema!({ "type": "string" $(, "pattern": $pattern)? }) }
        }
    )+};
}

text! {
    Name => format!("^{NAME}$"),
    Domain => format!("^{DOMAIN}$"),
    Key => "^[A-Za-z][A-Za-z0-9]*$",
    Host,
    Origin,
    Folder,
}

// --- [IDENTITIES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, JsonSchema, derive_more::Display)]
#[schemars(description = "Identity of one thing of one kind, written `<kind>:<name>`: the kind is part of the type, so a daemon's identity never \
    stands where a container's is wanted.")]
#[schemars(with = "String", rename = "Id_{KIND}", transform = Role::Kind { word: &KIND.to_string(), part: "name" })]
#[schemars(extend("pattern" = format!("^{KIND}:{}{NAME}$", reserved(KIND).into_iter().format_with("", |word, write| write(&format_args!("(?!{word}$)"))))))]
#[display("{KIND}:{name}")]
pub struct Id<const KIND: Kind> {
    pub name: Name,
}

impl<const KIND: Kind> FromStr for Id<KIND> {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once(':').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            Some((Ok(kind), name)) if kind == KIND && (KIND != Kind::Environment || reserved(KIND).is_none_or(|word| word != name)) => Name::try_new(name).map(|name| Self { name }),
            Some((Ok(_) | Err(_), _)) | None => Err(Refusal::Value { rule: Rule::Identity(KIND), found: s.to_owned() }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, JsonSchema, derive_more::Display)]
#[schemars(description = "Identity of a zone, written `zone:<domain>`, its domain refused as the whole text it was read from.")]
#[schemars(with = "String", extend("pattern" = format!("^zone:{DOMAIN}$")), transform = Role::Kind { word: "zone", part: "domain" })]
#[display("zone:{domain}")]
pub struct ZoneId {
    pub domain: Domain,
}

impl FromStr for ZoneId {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.strip_prefix("zone:").map(Domain::try_new) {
            Some(Ok(domain)) => Ok(Self { domain }),
            Some(Err(_)) | None => Err(Refusal::Value { rule: Rule::Zone, found: s.to_owned() }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, derive_more::Display)]
#[schemars(description = "A process of an app, by the app's identity and the process's name, which the `app` builder attaches to each row it \
    returns.")]
#[serde(deny_unknown_fields)]
#[display("process `{process}` of `{app}`")]
pub struct ProcessReference {
    #[schemars(description = "The app that declares it.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Its name under that app's `processes`.")]
    pub process: Name,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Owner {
    #[display("{}.{key}", app.name)]
    App { app: Id<{ Kind::App }>, key: Key },
    #[display("{name}")]
    Backend { name: Name },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Thing {
    #[display("{_0}")]
    Process(ProcessReference),
    #[display("`{_0}`")]
    Container(Id<{ Kind::Container }>),
    #[display("`{_0}`")]
    Daemon(Id<{ Kind::Daemon }>),
    #[display("`{_0}`")]
    Instance(Id<{ Kind::Instance }>),
    #[display("`{_0}`")]
    Part(Part),
}

impl JsonSchema for Thing {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "Thing".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut part = generator.subschema_for::<Part>();
        Role::Uncalled("Request").transform(&mut part);
        let process = generator.subschema_for::<ProcessReference>();
        let (container, daemon, instance) =
            (generator.subschema_for::<Id<{ Kind::Container }>>(), generator.subschema_for::<Id<{ Kind::Daemon }>>(), generator.subschema_for::<Id<{ Kind::Instance }>>());
        json_schema!({ "anyOf": [process, container, daemon, instance, part] })
    }
}

impl<'de> Tagged<'de> for Thing {
    const EXPECTED: &'static str = "a process, one object of `app` and `process`, the identity of a container, a daemon, or an instance, or a part's word";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        match word.split_once(':').map(|(kind, _)| kind.parse::<Kind>()) {
            Some(Ok(Kind::Container)) => word.parse().map(Self::Container).map_err(E::custom),
            Some(Ok(Kind::Daemon)) => word.parse().map(Self::Daemon).map_err(E::custom),
            Some(Ok(Kind::Instance)) => word.parse().map(Self::Instance).map_err(E::custom),
            Some(Ok(Kind::App | Kind::Machine | Kind::Environment) | Err(_)) => Err(E::invalid_value(Unexpected::Str(word), &Self::EXPECTED)),
            None => Part::deserialize(word.into_deserializer()).map(Self::Part),
        }
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        ProcessReference::deserialize(MapAccessDeserializer::new(map)).map(Self::Process)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn reserved(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Environment => Some("local"),
        Kind::App => Some("pg"),
        Kind::Container | Kind::Daemon | Kind::Machine | Kind::Instance => None,
    }
}

fn labelled(rest: &[u8]) -> bool { rest.len() < 63 && rest.last() != Some(&b'-') && rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')) }

fn dotted(text: &str) -> bool { text.len() <= 253 && text.split('.').all(|label| matches!(label.as_bytes(), [b'a'..=b'z' | b'0'..=b'9', rest @ ..] if labelled(rest))) }
