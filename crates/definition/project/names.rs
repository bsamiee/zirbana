use core::iter;
use core::net::{AddrParseError, IpAddr};
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

use heck::{AsShoutySnakeCase, AsSnakeCase, AsUpperCamelCase};
use nutype::nutype;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use strum::VariantArray;

use crate::category::Category;
use crate::errors::{Refusal, Rule};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const LABEL_LENGTH: usize = 63;
pub(crate) const DOMAIN_LENGTH: usize = 253;

pub const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in",
    "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
];

// --- [MODELS] --------------------------------------------------------------------------

#[nutype(
    validate(with = named, error = Refusal),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Borrow, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct Name(String);

impl Name {
    pub fn derived(prefix: &Self, claim: &str, suffix: Option<&str>) -> Result<Self, Refusal> {
        let spelling = format!("{prefix}-{claim}");
        let fits = suffix.map_or_else(|| Self::holds(&spelling), |suffix| Self::holds(&format!("{spelling}-{suffix}")));
        let spelling = if fits { spelling } else { format!("{prefix}-{}", hex::encode(&hmac_sha256::Hash::hash(claim.as_bytes())[..16])) };
        let name = Self::try_new(spelling)?;
        match (fits, suffix) {
            (false, Some(suffix)) => Self::try_new(format!("{name}-{suffix}")).map(|_| name),
            (true, _) | (false, None) => Ok(name),
        }
    }

    #[must_use]
    pub const fn holds(text: &str) -> bool {
        const fn valid(bytes: &[u8]) -> bool {
            match bytes {
                [] => true,
                [b'-', b'-', ..] | [b'-'] => false,
                [b'a'..=b'z' | b'0'..=b'9' | b'-', rest @ ..] => valid(rest),
                [_, ..] => false,
            }
        }
        match text.as_bytes() {
            [b'a'..=b'z', rest @ ..] => rest.len() < LABEL_LENGTH && valid(rest),
            [] | [_, ..] => false,
        }
    }
}

fn named(name: &str) -> Result<(), Refusal> { Name::holds(name).ok_or_else(|| Refusal::Value { rule: Rule::Name, found: name.to_owned() }) }

#[nutype(validate(with = domained, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr, SerializeDisplay))]
pub struct Domain(String);

impl Domain {
    #[must_use]
    pub const fn holds(text: &str) -> bool { dotted(text.as_bytes()) }
}

fn domained(domain: &str) -> Result<(), Refusal> { Domain::holds(domain).ok_or_else(|| Refusal::Value { rule: Rule::Domain, found: domain.to_owned() }) }

#[nutype(validate(with = hosted, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr, SerializeDisplay))]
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
        const fn valid(bytes: &[u8]) -> bool {
            match bytes {
                [] => true,
                [byte] => byte.is_ascii_alphanumeric() || *byte == b'_',
                _ => {
                    let (left, right) = bytes.split_at(bytes.len() / 2);
                    valid(left) && valid(right)
                }
            }
        }
        match text.as_bytes() {
            [first, rest @ ..] => (first.is_ascii_alphabetic() || *first == b'_') && valid(rest),
            [] => false,
        }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn dotted(text: &[u8]) -> bool {
    const fn valid(bytes: &[u8], length: usize, last: u8) -> bool {
        match (bytes, last) {
            ([], b'a'..=b'z' | b'0'..=b'9') => true,
            ([b'.', rest @ ..], b'a'..=b'z' | b'0'..=b'9') => valid(rest, 0, b'.'),
            ([b'-', ..], b'.') => false,
            ([byte @ (b'a'..=b'z' | b'0'..=b'9' | b'-'), rest @ ..], _) => length < LABEL_LENGTH && valid(rest, length + 1, *byte),
            _ => false,
        }
    }
    text.len() <= DOMAIN_LENGTH && valid(text, 0, b'.')
}

pub(crate) fn name_pattern() -> String { format!("(?!.{{{}}})[a-z](?:-?[a-z0-9])*", LABEL_LENGTH + 1) }

pub(crate) fn domain_pattern() -> String {
    let label = format!("[a-z0-9](?:[a-z0-9-]{{0,{}}}[a-z0-9])?", LABEL_LENGTH - 2);
    format!("(?!.{{{}}}){label}(?:\\.{label})*", DOMAIN_LENGTH + 1)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

#[macro_export]
macro_rules! literal {
    ($type:ident, $text:expr) => {{
        const { assert!($crate::names::$type::holds($text), "a literal its type's rule holds") };
        $crate::names::$type::try_new($text).expect("a literal its type's rule holds")
    }};
}
