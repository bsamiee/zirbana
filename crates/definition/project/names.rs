use core::iter;
use core::net::IpAddr;
use std::path::{Component, Path, PathBuf};

use heck::{AsShoutySnakeCase, AsSnakeCase, AsUpperCamelCase};
use nutype::nutype;
use sha2::{Digest, Sha256};
use strum::VariantArray;

use crate::errors::InvalidValue;
use crate::hosting::ServiceKind;
use crate::literal;
use crate::reference::Kind;
use crate::resource::connection::Property;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const NAME: &str = "[a-z](?:-?[a-z0-9])*";

const KEY: &str = "[A-Za-z][A-Za-z0-9]*(?:_[A-Za-z0-9]+)*";

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! text {
    ($($name:ident($expected:literal $(, $pattern:expr $(, $longest:literal)?)?) $(where $held:expr)?;)+) => {$(
        #[nutype::nutype(
            validate(with = $name::check, error = $crate::errors::InvalidValue),
            derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Borrow, Display, FromStr),
            derive_unchecked(serde_with::DeserializeFromStr, serde_with::SerializeDisplay)
        )]
        pub struct $name(String);

        impl $name {
            fn check(text: &str) -> Result<(), $crate::errors::InvalidValue> {
                $(
                    static PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| $crate::names::pattern($pattern));
                )?
                let held = true $(&& PATTERN.is_match(text) $(&& text.len() <= $longest)?)? $(&& ($held)(text))?;
                held.ok_or_else(|| $crate::errors::InvalidValue::new($expected, text))
            }
        }

        impl schemars::JsonSchema for $name {
            fn inline_schema() -> bool { true }

            fn schema_name() -> std::borrow::Cow<'static, str> { stringify!($name).into() }

            fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
                schemars::json_schema!({ "type": "string" $(, "pattern": $crate::names::pattern($pattern).as_str() $(, "maxLength": $longest)?)? })
            }
        }
    )+};
}

pub(crate) use text;

text! {
    Name("a name: a lowercase letter, then lowercase letters, digits, and inner hyphens, never two in a row, 63 characters at most", NAME, 63);
    Domain(
        "a domain: labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens, 63 characters at most, 253 in all",
        &domain(),
        253
    );
    Host("a host: an IP address, or labels as a domain holds them whose last label is not digits alone")
        where |host: &str| host.parse::<IpAddr>().is_ok() || Domain::check(host).is_ok() && !host.rsplit('.').next().is_some_and(is_number);
    UserName("a user name: not empty, with no control character, `:`, or `/`, no space at either end, neither `.` nor `..`, and neither digits alone nor `-` and digits", r"[^\x00-\x1F\x7F:/]+")
        where |name: &str| !matches!(name, "." | "..") && name.trim_matches(' ') == name && !is_number(name.strip_prefix('-').unwrap_or(name));
    Key("a key: an ASCII letter, then ASCII letters, digits and single interior underscores", KEY);
    Label("a label: a name, or a key", &format!("{NAME}|{KEY}"));
    Platform("a platform: an operating system, an architecture and an optional variant, such as `linux/arm64/v8`", "[a-z0-9]+(?:/[a-z0-9]+){1,2}")
        where |platform: &str| platform.split('/').all(|part| part.parse::<Kind>().is_err());
    VariableName("a variable name: an ASCII letter or `_`, then ASCII letters, digits, and `_`", "[A-Za-z_][A-Za-z0-9_]*");
    ContainerVariable("a container's variable name: not empty, with no `=` and no NUL character", r"[^=\x00]+");
}

impl Name {
    pub fn derived(prefix: &Self, claim: &str, suffix: Option<&str>) -> Result<Self, InvalidValue> {
        let ends = |name: Self| suffix.map_or(Ok(()), |suffix| Self::check(&format!("{name}-{suffix}"))).map(|()| name);
        let spelled = Self::try_new(format!("{prefix}-{claim}")).and_then(ends);
        spelled.or_else(|_| Self::try_new(format!("{prefix}-{}", hex::encode(&Sha256::digest(claim.as_bytes()).0[..16]))).and_then(ends))
    }
}

impl Default for UserName {
    fn default() -> Self { literal!(UserName, "root") }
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

    #[must_use]
    pub fn is_javascript_member(&self) -> bool {
        const MEMBERS: &[&str] = &["constructor", "hasOwnProperty", "isPrototypeOf", "propertyIsEnumerable", "toJSON", "toLocaleString", "toString", "valueOf"];
        MEMBERS.binary_search(&self.as_ref()).is_ok()
    }
}

impl From<&Name> for Label {
    #[expect(clippy::expect_used, reason = "A label holds every name")]
    fn from(value: &Name) -> Self { Self::try_new(value.to_string()).expect("a label of a name") }
}

impl From<&Key> for Label {
    #[expect(clippy::expect_used, reason = "A label holds every key")]
    fn from(value: &Key) -> Self { Self::try_new(value.to_string()).expect("a label of a key") }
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

impl schemars::JsonSchema for Folder {
    fn inline_schema() -> bool { true }

    fn schema_name() -> std::borrow::Cow<'static, str> { "Folder".into() }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema { generator.subschema_for::<String>() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn python_identifier(word: &str) -> String {
    const RESERVED: &[&str] = &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
        "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
    ];
    let name = AsSnakeCase(word).to_string();
    if RESERVED.binary_search(&name.as_str()).is_ok() { format!("{name}_") } else { name }
}

#[expect(clippy::expect_used, reason = "Each pattern is a literal of the engine")]
pub(crate) fn pattern(grammar: &str) -> regex::Regex { regex::Regex::new(&format!("^(?:{grammar})$")).expect("a regular expression") }

pub(crate) fn domain() -> String {
    const LABEL: &str = "[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?";
    format!(r"{LABEL}(?:\.{LABEL})*")
}

fn is_number(text: &str) -> bool { text.bytes().all(|byte| byte.is_ascii_digit()) }

// --- [COMPOSITION] ---------------------------------------------------------------------

#[macro_export]
macro_rules! literal {
    ($type:ident, $text:expr) => {
        $crate::names::$type::try_new($text).expect("a literal its type's rule holds")
    };
}
