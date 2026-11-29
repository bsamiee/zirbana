use core::iter;
use core::marker::ConstParamTy;
use core::net::{AddrParseError, IpAddr};
use core::str::FromStr;
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

use heck::{AsShoutySnakeCase, AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools as _;
use nutype::nutype;
use schemars::transform::Transform as _;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, IntoDeserializer as _, MapAccess, Unexpected};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use strum::VariantArray as _;

use crate::{Category, Refusal, Role, Rule, Tagged};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum EngineRole {
    Migrator,
    Mover,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const LOCAL: &str = "local";

pub(crate) const LABEL_LENGTH: usize = 63;
pub(crate) const DOMAIN_LENGTH: usize = 253;

pub const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in",
    "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
];

pub const ENGINE_ROLE_SUFFIX: usize = {
    let (mut longest, mut rest) = (0, EngineRole::VARIANTS);
    while let [role, others @ ..] = rest {
        longest = if suffix(*role).len() > longest { suffix(*role).len() } else { longest };
        rest = others;
    }
    longest
};

// --- [MODELS] --------------------------------------------------------------------------

// --- [TEXT]

#[nutype(
    validate(with = named, error = Refusal),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct Name(String);

impl Name {
    #[must_use]
    pub const fn holds(text: &str) -> bool {
        match text.as_bytes() {
            [b'a'..=b'z', rest @ ..] => labelled(rest) && !doubled(rest),
            [] | [_, ..] => false,
        }
    }
}

fn named(name: &str) -> Result<(), Refusal> { Name::holds(name).ok_or_else(|| Refusal::Value { rule: Rule::Name, found: name.to_owned() }) }

#[nutype(validate(with = domained, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Domain(String);

impl Domain {
    #[must_use]
    pub const fn holds(text: &str) -> bool { dotted(text.as_bytes()) }
}

fn domained(domain: &str) -> Result<(), Refusal> { Domain::holds(domain).ok_or_else(|| Refusal::Value { rule: Rule::Domain, found: domain.to_owned() }) }

#[nutype(validate(with = hosted, error = Refusal), derive(Debug, Clone, PartialEq, Eq, AsRef, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Host(String);

fn hosted(host: &str) -> Result<(), Refusal> {
    let numbered = host.rsplit('.').next().is_some_and(|label| label.bytes().all(|byte| byte.is_ascii_digit()));
    match host.parse::<IpAddr>() {
        Ok(_) => Ok(()),
        Err(AddrParseError { .. }) if !numbered && dotted(host.as_bytes()) => Ok(()),
        Err(AddrParseError { .. }) => Err(Refusal::Value { rule: Rule::Host, found: host.to_owned() }),
    }
}

#[nutype(
    validate(with = keyed, error = Refusal),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct Key(String);

fn keyed(key: &str) -> Result<(), Refusal> {
    const SNAKE: &[&str] = &[
        "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate", "do", "dyn", "else", "enum", "extern", "false", "field", "final", "fn", "for", "gen", "if", "impl",
        "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref", "return", "self", "static", "str", "struct", "super", "trait", "true", "try", "type", "typeof",
        "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
    ];
    const MEMBERS: &[&str] = &[
        "Clone",
        "Deconstruct",
        "EqualityContract",
        "Equals",
        "Finalize",
        "Fixtures",
        "GetHashCode",
        "GetType",
        "Load",
        "MemberwiseClone",
        "PrintMembers",
        "ReferenceEquals",
        "Resources",
        "ToString",
    ];
    let spelled = || {
        let (snake, camel) = (AsSnakeCase(key).to_string(), AsUpperCamelCase(key).to_string());
        let spoken = [PYTHON_KEYWORDS, SNAKE].iter().any(|words| words.binary_search(&snake.as_str()).is_ok());
        let recorded = camel.strip_suffix("Values").is_some_and(|stem| Category::VARIANTS.iter().any(|category| stem.starts_with(&AsUpperCamelCase(category.to_string()).to_string())));
        key != "toJSON" && !spoken && !recorded && MEMBERS.binary_search(&camel.as_str()).is_err()
    };
    match key.as_bytes() {
        [first, rest @ ..] if first.is_ascii_alphabetic() && rest.iter().all(u8::is_ascii_alphanumeric) && spelled() => Ok(()),
        [] | [_, ..] => Err(Refusal::Value { rule: Rule::Key, found: key.to_owned() }),
    }
}

#[nutype(validate(with = inside, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deref, TryFrom), derive_unchecked(serde::Serialize))]
pub struct Folder(PathBuf);

impl Folder {
    #[must_use]
    #[expect(clippy::expect_used, reason = "Normal components of two folders hold UTF-8 text with no root, parent, or NUL, all a folder admits")]
    pub fn join(&self, inner: &Self) -> Self {
        let joined = iter::chain(self.components(), inner.components()).filter(|component| matches!(component, Component::Normal(_))).collect::<PathBuf>();
        Self::try_new(joined).expect("a folder of two folders' components")
    }
}

fn inside(folder: &Path) -> Result<(), Refusal> {
    let relative = folder.components().all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
    match folder.to_str() {
        Some(text) if relative && !text.contains('\0') => Ok(()),
        Some(_) | None => Err(Refusal::Value { rule: Rule::Folder, found: folder.display().to_string() }),
    }
}

#[nutype(
    validate(with = variable, error = Refusal),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Borrow, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct VariableName(String);

impl VariableName {
    #[must_use]
    pub const fn holds(text: &str) -> bool {
        let mut rest = match text.as_bytes() {
            [first, rest @ ..] if first.is_ascii_alphabetic() || *first == b'_' => rest,
            [] | [_, ..] => return false,
        };
        while let [byte, others @ ..] = rest {
            if !(byte.is_ascii_alphanumeric() || *byte == b'_') {
                return false;
            }
            rest = others;
        }
        true
    }
}

impl From<&Key> for VariableName {
    #[expect(clippy::expect_used, reason = "`ZIRBANA_` and a key's ASCII letters and digits in upper snake case hold ASCII letters, digits, and `_` alone")]
    fn from(value: &Key) -> Self { Self::try_new(format!("ZIRBANA_{}", AsShoutySnakeCase(value.as_ref()))).expect("a variable of a key") }
}

fn variable(name: &str) -> Result<(), Refusal> { VariableName::holds(name).ok_or_else(|| Refusal::Value { rule: Rule::VariableName, found: name.to_owned() }) }

#[nutype(
    validate(with = contained, error = Refusal),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Borrow, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct ContainerVariable(String);

fn contained(name: &str) -> Result<(), Refusal> { (!name.is_empty() && !name.contains(['=', '\0'])).ok_or_else(|| Refusal::Value { rule: Rule::ContainerVariable, found: name.to_owned() }) }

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
    Name => format!("^{}$", name_pattern()),
    Domain => format!("^{}$", domain_pattern()),
    Key => "^[A-Za-z][A-Za-z0-9]*$",
    VariableName => "^[A-Za-z_][A-Za-z0-9_]*$",
    ContainerVariable => "^[^=\\u0000]+$",
    Host,
    Folder,
}

// --- [IDENTITIES]

macro_rules! field {
    ($type:ty, $field:ident) => {{
        let _: usize = core::mem::offset_of!($type, $field);
        stringify!($field)
    }};
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, JsonSchema, derive_more::Display)]
#[schemars(description = "Identity of one thing of one kind, written `<kind>:<name>`: the kind is part of the type, so a daemon's identity never \
    stands where a container's is wanted.")]
#[schemars(with = "String", rename = "Id_{KIND}", transform = Role::Kind { word: &KIND.to_string(), part: field!(Self, name) })]
#[schemars(extend("pattern" = format!("^{KIND}:{}{}$", reserved(KIND).into_iter().format_with("", |word, write| write(&format_args!("(?!{word}$)"))), name_pattern())))]
#[display("{KIND}:{name}")]
pub struct Id<const KIND: Kind> {
    name: Name,
}

impl<const KIND: Kind> Id<KIND> {
    #[must_use]
    pub const fn name(&self) -> &Name { &self.name }
}

impl<const KIND: Kind> TryFrom<Name> for Id<KIND> {
    type Error = Refusal;

    fn try_from(value: Name) -> Result<Self, Self::Error> {
        match reserved(KIND) {
            Some(word) if value.as_ref() == word => Err(Refusal::Value { rule: Rule::Identity(KIND), found: format!("{KIND}:{value}") }),
            Some(_) | None => Ok(Self { name: value }),
        }
    }
}

impl<const KIND: Kind> FromStr for Id<KIND> {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once(':').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            Some((Ok(kind), name)) if kind == KIND => Name::try_new(name).and_then(Self::try_from),
            Some((Ok(_) | Err(_), _)) | None => Err(Refusal::Value { rule: Rule::Identity(KIND), found: s.to_owned() }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, JsonSchema, derive_more::Display)]
#[schemars(description = "Identity of a zone, written `zone:<domain>`, its domain refused as the whole text it was read from.")]
#[schemars(with = "String", extend("pattern" = format!("^zone:{}$", domain_pattern())), transform = Role::Kind { word: "zone", part: field!(Self, domain) })]
#[display("zone:{domain}")]
pub struct ZoneId {
    pub domain: Domain,
}

impl FromStr for ZoneId {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.strip_prefix("zone:").map(Domain::try_new) {
            Some(Ok(domain)) => Ok(Self { domain }),
            Some(Err(
                Refusal::Value { rule: _, found: _ }
                | Refusal::Duplicate { subject: _, by: _ }
                | Refusal::Unresolved { subject: _, names: _, within: _ }
                | Refusal::Unhonored { subject: _, field: _, by: _, within: _ }
                | Refusal::Cycle { daemon: _, within: _ },
            ))
            | None => Err(Refusal::Value { rule: Rule::Zone, found: s.to_owned() }),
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
        Kind::Environment => Some(LOCAL),
        Kind::App => Some("pg"),
        Kind::Container | Kind::Daemon | Kind::Machine | Kind::Instance => None,
    }
}

#[must_use]
pub fn engine_role(spelling: &str, role: EngineRole) -> String { format!("{spelling}{}", suffix(role)) }

const fn suffix(role: EngineRole) -> &'static str {
    match role {
        EngineRole::Migrator => "_owner",
        EngineRole::Mover => "_mover",
    }
}

const fn labelled(rest: &[u8]) -> bool {
    let mut bytes = rest;
    while let [byte, others @ ..] = bytes {
        if !matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-') {
            return false;
        }
        bytes = others;
    }
    rest.len() < LABEL_LENGTH && !matches!(rest, [.., b'-'])
}

const fn doubled(text: &[u8]) -> bool {
    let mut bytes = text;
    while let [byte, others @ ..] = bytes {
        if *byte == b'-' && matches!(others, [b'-', ..]) {
            return true;
        }
        bytes = others;
    }
    false
}

const fn dotted(text: &[u8]) -> bool {
    let (mut bytes, mut length, mut last) = (text, 0, b'.');
    while let [byte, others @ ..] = bytes {
        let held = matches!((*byte, last), (b'.' | b'-', b'a'..=b'z' | b'0'..=b'9') | (b'-', b'-') | (b'a'..=b'z' | b'0'..=b'9', _));
        length = if *byte == b'.' { 0 } else { length + 1 };
        if !held || length > LABEL_LENGTH {
            return false;
        }
        (bytes, last) = (others, *byte);
    }
    text.len() <= DOMAIN_LENGTH && matches!(last, b'a'..=b'z' | b'0'..=b'9')
}

fn name_pattern() -> String { format!("(?!.{{{}}})[a-z](?:-?[a-z0-9])*", LABEL_LENGTH + 1) }

fn domain_pattern() -> String {
    let label = format!("[a-z0-9](?:[a-z0-9-]{{0,{}}}[a-z0-9])?", LABEL_LENGTH - 2);
    format!("(?!.{{{}}}){label}(?:\\.{label})*", DOMAIN_LENGTH + 1)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

#[macro_export]
macro_rules! literal {
    ($type:ident, $text:expr) => {{
        const { assert!($crate::$type::holds($text), "a literal its type's rule holds") };
        #[expect(clippy::expect_used, reason = "A literal its type's rule held at compile time")]
        let literal = $crate::$type::try_new($text).expect("a literal its type's rule holds");
        literal
    }};
}
