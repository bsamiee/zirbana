use core::iter;
use core::net::{AddrParseError, IpAddr};
use std::path::{Component, Path, PathBuf};

use heck::{AsShoutySnakeCase, AsUpperCamelCase};
use nutype::nutype;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use strum::VariantArray;

use crate::errors::InvalidValue;
use crate::hosting::ServiceKind;
use crate::reference::Kind;
use crate::resource::connection::Property;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LABEL_LENGTH: usize = 63;

pub(crate) const DOMAIN_LENGTH: usize = 253;

pub const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in",
    "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
];

// --- [TYPES] ---------------------------------------------------------------------------

#[nutype(
    validate(with = validate_name, error = InvalidValue),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Borrow, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct Name(String);

impl Name {
    pub fn derived(prefix: &Self, claim: &str, suffix: Option<&str>) -> Result<Self, InvalidValue> {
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

fn validate_name(name: &str) -> Result<(), InvalidValue> {
    let expected = || format!("a name: a lowercase letter, then lowercase letters, digits, and inner hyphens, never two in a row, {LABEL_LENGTH} characters at most");
    Name::holds(name).ok_or_else(|| InvalidValue::new(expected(), name))
}

#[nutype(
    validate(with = validate_domain, error = InvalidValue),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct Domain(String);

impl Domain {
    #[must_use]
    pub const fn holds(text: &str) -> bool { dotted(text.as_bytes()) }
}

fn validate_domain(domain: &str) -> Result<(), InvalidValue> {
    let expected = || {
        format!(
            "a domain: labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens, {LABEL_LENGTH} \
             characters at most, {DOMAIN_LENGTH} in all"
        )
    };
    Domain::holds(domain).ok_or_else(|| InvalidValue::new(expected(), domain))
}

#[nutype(
    validate(with = validate_host, error = InvalidValue),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct Host(String);

fn validate_host(host: &str) -> Result<(), InvalidValue> {
    let numbered = host.rsplit('.').next().is_some_and(|label| label.bytes().all(|byte| byte.is_ascii_digit()));
    match host.parse::<IpAddr>() {
        Ok(_) => Ok(()),
        Err(AddrParseError { .. }) if !numbered && dotted(host.as_bytes()) => Ok(()),
        Err(AddrParseError { .. }) => Err(InvalidValue::new("a host: an IP address, or labels as a domain holds them whose last label is not digits alone", host)),
    }
}

#[nutype(
    validate(with = validate_user, error = InvalidValue),
    default = "root",
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Default, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct UserName(String);

fn validate_user(name: &str) -> Result<(), InvalidValue> {
    let numeric = name.strip_prefix('-').unwrap_or(name).bytes().all(|byte| byte.is_ascii_digit());
    let marked = name.contains(|character: char| character.is_ascii_control() || matches!(character, ':' | '/'));
    let kept = !numeric && !marked && !matches!(name, "." | "..") && !name.starts_with(' ') && !name.ends_with(' ');
    kept.ok_or_else(|| {
        InvalidValue::new("a user name: not empty, with no control character, `:`, or `/`, no space at either end, neither `.` nor `..`, and neither digits alone nor `-` and digits", name)
    })
}

#[nutype(
    validate(with = validate_key, error = InvalidValue),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct Key(String);

fn validate_key(key: &str) -> Result<(), InvalidValue> {
    let words = key.split('_').all(|word| !word.is_empty() && word.bytes().all(|part| part.is_ascii_alphanumeric()));
    (words && key.starts_with(|letter: char| letter.is_ascii_alphabetic())).ok_or_else(|| InvalidValue::new("a key: an ASCII letter, then ASCII letters, digits and single interior underscores", key))
}

impl Key {
    #[must_use]
    pub fn is_dotnet_member(&self) -> bool {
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
            "ResourceValues",
            "Resources",
            "ToString",
        ];
        let name = AsUpperCamelCase(self.as_ref()).to_string();
        let is_record = name.strip_suffix("Connection").is_some_and(|stem| ServiceKind::VARIANTS.iter().any(|category| stem.starts_with(&AsUpperCamelCase(category.to_string()).to_string())));
        is_record || MEMBERS.binary_search(&name.as_str()).is_ok()
    }
}

#[nutype(
    validate(with = validate_label, error = InvalidValue),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Display, FromStr)
)]
pub struct Label(String);

fn validate_label(label: &str) -> Result<(), InvalidValue> { validate_name(label).or_else(|_| validate_key(label)) }

impl From<&Name> for Label {
    #[expect(clippy::expect_used, reason = "A label holds every name")]
    fn from(value: &Name) -> Self { Self::try_new(value.to_string()).expect("a label of a name") }
}

impl From<&Key> for Label {
    #[expect(clippy::expect_used, reason = "A label holds every key")]
    fn from(value: &Key) -> Self { Self::try_new(value.to_string()).expect("a label of a key") }
}

#[nutype(
    validate(with = validate_platform, error = InvalidValue),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct Platform(String);

fn validate_platform(platform: &str) -> Result<(), InvalidValue> {
    let parts = platform.split('/').collect::<Vec<_>>();
    let spelled = parts.iter().all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()) && part.parse::<Kind>().is_err());
    (spelled && matches!(parts.as_slice(), [_, _] | [_, _, _]))
        .ok_or_else(|| InvalidValue::new("a platform: an operating system, an architecture and an optional variant, such as `linux/arm64/v8`", platform))
}

#[nutype(
    validate(with = validate_folder, error = InvalidValue),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deref, TryFrom, Serialize, Deserialize)
)]
pub struct Folder(PathBuf);

impl Folder {
    #[must_use]
    #[expect(clippy::expect_used, reason = "Normal components of two folders hold UTF-8 text with no root, parent, or NUL, all a folder admits")]
    pub fn join(&self, inner: &Self) -> Self {
        let joined = iter::chain(self.components(), inner.components()).filter(|component| matches!(component, Component::Normal(_))).collect::<PathBuf>();
        Self::try_new(joined).expect("a folder of two folders' components")
    }
}

fn validate_folder(folder: &Path) -> Result<(), InvalidValue> {
    let relative = folder.components().all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
    match folder.to_str() {
        Some(text) if relative && !text.contains('\0') => Ok(()),
        Some(_) | None => Err(InvalidValue::new("a folder inside its app's folder: a relative path of UTF-8 text with no `..` component and no NUL character", folder.display().to_string())),
    }
}

#[nutype(
    validate(with = validate_variable, error = InvalidValue),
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

impl VariableName {
    #[must_use]
    #[expect(clippy::expect_used, reason = "A variable name, `_` and letters, digits and `_` form a variable name")]
    pub(crate) fn suffixed(&self, property: Property) -> Self { Self::try_new(format!("{self}_{property}")).expect("a variable of a property") }
}

impl From<&Key> for VariableName {
    #[expect(clippy::expect_used, reason = "`ZIRBANA_` and a key's ASCII letters and digits in upper snake case hold ASCII letters, digits, and `_` alone")]
    fn from(value: &Key) -> Self { Self::try_new(format!("ZIRBANA_{}", AsShoutySnakeCase(value.as_ref()))).expect("a variable of a key") }
}

fn validate_variable(name: &str) -> Result<(), InvalidValue> {
    VariableName::holds(name).ok_or_else(|| InvalidValue::new("a variable name: an ASCII letter or `_`, then ASCII letters, digits, and `_`", name))
}

#[nutype(
    validate(with = validate_container_variable, error = InvalidValue),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Borrow, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct ContainerVariable(String);

fn validate_container_variable(name: &str) -> Result<(), InvalidValue> {
    (!name.is_empty() && !name.contains(['=', '\0'])).ok_or_else(|| InvalidValue::new("a container's variable name: not empty, with no `=` and no NUL character", name))
}

macro_rules! text_schema {
    ($($text:ident as $name:literal { inline: $inline:literal $(, $key:literal: $value:expr)* $(,)? }),+ $(,)?) => {$(
        impl schemars::JsonSchema for $text {
            fn inline_schema() -> bool { $inline }

            fn schema_name() -> std::borrow::Cow<'static, str> { $name.into() }

            fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema { schemars::json_schema!({ "type": "string" $(, $key: $value)* }) }
        }
    )+};
}

pub(crate) use text_schema;

text_schema! {
    Name as "Name" { inline: true, "pattern": format!("^{}$", name_pattern()) },
    Domain as "Domain" { inline: true, "pattern": format!("^{}$", domain_pattern()) },
    Key as "Key" { inline: true, "pattern": "^[A-Za-z][A-Za-z0-9]*(_[A-Za-z0-9]+)*$" },
    VariableName as "VariableName" { inline: true, "pattern": "^[A-Za-z_][A-Za-z0-9_]*$" },
    ContainerVariable as "ContainerVariable" { inline: true, "pattern": "^[^=\\u0000]+$" },
    Host as "Host" { inline: true },
    Folder as "Folder" { inline: true },
    UserName as "UserName" { inline: false, "description": "Name of a user of a host: one a daemon runs as, or one a machine is reached as." },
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
