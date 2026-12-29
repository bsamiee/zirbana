use core::{net::IpAddr, ops::Deref, str::FromStr};
use std::path::{Component, Path, PathBuf};

use heck::{AsShoutySnakeCase, AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::Serialize;
use serde_with::DeserializeFromStr;
use sha2::{Digest, Sha256};
use strum::VariantArray;
use url::{Position, Url};

use crate::resource::connection::{Interface, Property};
use crate::{errors::InvalidValue, quantities::Duration, reference::Kind};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const NAME: &str = "[a-z](?:-?[a-z0-9])*";

const KEY: &str = "[A-Za-z][A-Za-z0-9]*(?:_[A-Za-z0-9]+)*";

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! text {
    (@named($expected:literal, $text:ident)) => { $crate::errors::InvalidValue::new($expected, $text) };
    (@verbatim($expected:literal, $text:ident)) => { $crate::errors::InvalidValue { expected: $expected.into(), found: Some($text.to_owned()) } };
    (@withheld($expected:literal, $text:ident)) => { $crate::errors::InvalidValue::withheld($expected) };
    ($($name:ident($found:ident $expected:literal $(, $pattern:expr $(, $longest:expr)?)?) $(like $example:literal)? $(where $held:expr)?;)+) => {$(
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde_with::DeserializeFromStr, serde_with::SerializeDisplay, derive_more::AsRef, derive_more::Display)]
        #[as_ref(str)]
        pub struct $name(String);

        impl $name {
            pub fn try_new(text: impl Into<String>) -> Result<Self, $crate::errors::InvalidValue> {
                let text = text.into();
                Self::check(&text).map(|()| Self(text))
            }

            fn check(text: &str) -> Result<(), $crate::errors::InvalidValue> {
                $(
                    static PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| $crate::names::pattern($pattern));
                )?
                let held = true $(&& PATTERN.is_match(text) $(&& text.len() <= $longest)?)? $(&& ($held)(text))?;
                held.ok_or_else(|| $crate::names::text!(@$found($expected, text)))
            }
        }

        impl core::str::FromStr for $name {
            type Err = $crate::errors::InvalidValue;

            fn from_str(text: &str) -> Result<Self, Self::Err> { Self::try_new(text) }
        }

        impl core::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str { &self.0 }
        }

        impl schemars::JsonSchema for $name {
            fn inline_schema() -> bool { true }

            fn schema_name() -> std::borrow::Cow<'static, str> { stringify!($name).into() }

            fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
                schemars::json_schema!({ "type": "string" $(, "pattern": $crate::names::pattern($pattern).as_str() $(, "maxLength": $longest)?)? $(, "examples": [$example])? })
            }
        }
    )+};
}

pub(crate) use text;

text! {
    Name(named "a name such as `shop-api`: a lowercase letter, then lowercase letters, digits and single hyphens between them, at most 63 characters", NAME, 63);
    Domain(named "a domain such as `shop.example.com`: lowercase letters, digits and inner hyphens between its dots, at most 63 characters each, with no port, path or final dot", &domain(), 253);
    Host(withheld "a host: an IP address, or a lowercase name such as `web.example.com`, with no port and no brackets")
        where |host: &str| host.parse::<IpAddr>().is_ok() || Domain::check(host).is_ok() && !host.rsplit('.').next().is_some_and(is_number);
    UserName(withheld "a user name such as `deploy`: no `:` or `/`, no space at either end, and no number alone", r"[^\x00-\x1F\x7F:/]+")
        where |name: &str| !matches!(name, "." | "..") && name.trim_matches(' ') == name && !is_number(name.strip_prefix('-').unwrap_or(name));
    Key(named "a key such as `mainDb` or `main_db`: an ASCII letter, then ASCII letters, digits and single underscores between them", KEY);
    Label(named "a name such as `shop-api`, or a key such as `mainDb`", &format!("{NAME}|{KEY}"));
    Platform(named "a platform such as `linux/amd64` or `linux/arm64/v8`, in lowercase", "[a-z0-9]+(?:/[a-z0-9]+){1,2}")
        where |platform: &str| platform.split('/').all(|part| part.parse::<Kind>().is_err());
    VariableName(withheld "a variable name such as `LOG_LEVEL`: ASCII letters, digits and `_`, with no digit first", "[A-Za-z_][A-Za-z0-9_]*");
    HeaderName(named "an HTTP header name such as `x-api-key`: ASCII letters, digits, `-` and `_`", "[A-Za-z0-9_-]+");
    Threshold(
        named "a rule such as `disk=above:0.9:10m:3m` or `heartbeat=absent:5m`: a name, then `above` or `below` with a limit, a duration and a freshness, or `absent` with a duration",
        r"[^=:\s]+=(?:(?:above|below):-?[0-9]+(?:\.[0-9]+)?(?::[^:]+){2}|absent:[^:]+)"
    ) like "disk=above:0.9:10m:3m"
        where |rule: &str| rule.split(':').skip(1 + usize::from(!rule.contains("=absent:"))).all(|length| length.parse::<Duration>().is_ok());
    ContainerVariable(withheld "a container's variable name such as `LOG_LEVEL`: any text without `=` and NUL", r"[^=\x00]+");
    Folder(withheld "a path such as `./apps/web`: relative, with no `..`, `://` or NUL")
        where |path: &str| !path.contains('\0') && !path.contains("://") && Path::new(path).components().all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
}

impl Name {
    pub fn derived(prefix: &Self, claim: &str, suffix: Option<&str>) -> Result<Self, InvalidValue> {
        let named = |end: &str| {
            let name = Self::try_new(format!("{prefix}-{end}"))?;
            suffix.map_or(Ok(()), |suffix| Self::check(&format!("{name}-{suffix}"))).map(|()| name)
        };
        named(claim).or_else(|_| named(&hex::encode(&Sha256::digest(claim.as_bytes()).0[..16])))
    }
}

impl Default for UserName {
    fn default() -> Self { Self("root".to_owned()) }
}

impl Key {
    #[must_use]
    pub fn is_dotnet_member(&self) -> bool {
        const MEMBERS: &[&str] =
            &["Clone", "Deconstruct", "EqualityContract", "Equals", "GetHashCode", "GetType", "Load", "MemberwiseClone", "PrintMembers", "ReferenceEquals", "ResourceValues", "Resources", "ToString"];
        let name = AsUpperCamelCase(&self.0).to_string();
        MEMBERS.contains(&name.as_str()) || Interface::VARIANTS.iter().any(|interface| name == format!("{interface}Connection"))
    }

    #[must_use]
    pub fn is_javascript_member(&self) -> bool {
        const MEMBERS: &[&str] = &["constructor", "hasOwnProperty", "isPrototypeOf", "propertyIsEnumerable", "toJSON", "toLocaleString", "toString", "valueOf"];
        MEMBERS.contains(&self.as_ref())
    }
}

impl From<&Name> for Label {
    fn from(value: &Name) -> Self { Self(value.0.clone()) }
}

impl From<&Key> for Label {
    fn from(value: &Key) -> Self { Self(value.0.clone()) }
}

impl VariableName {
    #[must_use]
    pub(crate) fn suffixed(&self, property: Property) -> Self { Self(format!("{self}_{property}")) }
}

impl From<&Key> for VariableName {
    fn from(value: &Key) -> Self { Self(format!("ZIRBANA_{}", AsShoutySnakeCase(&value.0))) }
}

impl Folder {
    pub(crate) fn normalized_path(&self) -> PathBuf { self.components().filter(|&component| component != Component::CurDir).collect() }

    #[must_use]
    pub fn join(&self, inner: &Self) -> Self { Self([self, inner].into_iter().flat_map(|folder| folder.0.split('/')).filter(|name| !matches!(*name, "" | ".")).join("/")) }

    #[must_use]
    pub fn parent(&self) -> Option<Self> { Path::parent(self)?.to_str().map(|parent| Self(parent.to_owned())) }
}

impl Deref for Folder {
    type Target = Path;

    fn deref(&self) -> &Path { Path::new(&self.0) }
}

macro_rules! endpoint {
    ($($name:ident($($scheme:literal)|+, $expected:literal);)+) => {$(
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, Serialize, JsonSchema, derive_more::AsRef, derive_more::Debug, derive_more::Display)]
        #[schemars(with = "Url")]
        #[display("{}", redacted_url(_0))]
        #[debug("{self}")]
        pub struct $name(Url);

        impl $name {
            #[must_use]
            pub fn disclosed(&self) -> Self { Self(redacted_url(&self.0)) }
        }

        impl FromStr for $name {
            type Err = InvalidValue;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                let url = Url::parse(text).map_err(|reason| InvalidValue::withheld(format!("{} ({reason})", $expected)))?;
                [$($scheme),+].contains(&url.scheme()).then_some(Self(url)).ok_or_else(|| InvalidValue::withheld($expected))
            }
        }
    )+};
}

endpoint! {
    Endpoint("http" | "https", "an HTTP or HTTPS URL such as `https://otel.example.com:4318`");
    HttpsEndpoint("https", "an HTTPS URL such as `https://netbird.example.com/api`");
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn python_identifier(word: &str) -> String {
    const RESERVED: &str = "and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with \
        yield";
    identifier(AsSnakeCase(word).to_string(), RESERVED)
}

#[must_use]
pub fn javascript_identifier(name: String) -> String {
    const RESERVED: &str = "arguments await break case catch class const continue debugger default delete do else enum eval export extends false finally for function if implements import in \
        instanceof interface let new null package private protected public return static super switch this throw true try typeof var void while with yield";
    identifier(name, RESERVED)
}

fn identifier(name: String, reserved: &str) -> String {
    match name {
        name if reserved.split(' ').any(|word| word == name) => format!("{name}_"),
        name if name.starts_with(char::is_alphabetic) => name,
        name => format!("_{name}"),
    }
}

#[must_use]
#[expect(clippy::expect_used, reason = "The origin, path and names of an address are an address")]
pub fn redacted_url(url: &Url) -> Url {
    let stated = format!("{}{}", &url[..Position::BeforeUsername], &url[Position::BeforeHost..Position::AfterPath]);
    let mut names = url.query_pairs().filter(|(_, value)| !value.is_empty()).map(|(name, _)| (name, "withheld"));
    match names.next() {
        None => stated.parse(),
        Some(first) => Url::parse_with_params(&stated, core::iter::once(first).chain(names)),
    }
    .expect("an address")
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
        $text.parse::<$crate::names::$type>().expect("a literal its type's rule holds")
    };
}
