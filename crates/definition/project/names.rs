use core::{fmt, net::IpAddr, ops::Deref, str::FromStr};
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

use email_address::{EmailAddress, Options};
use heck::{AsShoutySnakeCase, AsSnakeCase};
use http::uri::PathAndQuery;
use itertools::Itertools;
use percent_encoding::percent_decode_str;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::DeserializeFromStr;
use sha2::{Digest, Sha256};
use url::{Position, Url};

use crate::{errors::InvalidValue, reference::Kind};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const NAME: &str = "[a-z](?:-?[a-z0-9])*";

const KEY: &str = "[A-Za-z][A-Za-z0-9]*(?:_[A-Za-z0-9]+)*";

pub(crate) const PATH: &str = r"/(?:[^/?#\x00-\x20\x7f][^?#\x00-\x20\x7f]*)?";

pub const DOTNET_MEMBERS: &[&str] = &["Clone", "Deconstruct", "EqualityContract", "Equals", "Finalize", "GetHashCode", "GetType", "MemberwiseClone", "PrintMembers", "ReferenceEquals", "ToString"];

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
    Domain(named "a domain such as `shop.example.com`: lowercase letters, digits and inner hyphens, at most 63 between two dots, with no port, path or final dot, and no number last", &domain(), 253)
        where |domain: &str| !domain.rsplit('.').next().is_some_and(is_number);
    Hostname(named "a hostname such as `shop.example.com`, or `*.example.com` for every name one level below `example.com`", &format!(r"(?:\*\.)?{}", domain()), 253);
    Host(withheld "a host: an IP address, or a lowercase name such as `web.example.com`, with no port and no brackets")
        where |host: &str| host.parse::<IpAddr>().is_ok() || Domain::check(host).is_ok();
    UserName(withheld "a user name such as `deploy`: no `:` or `/`, no space at either end, and no number alone", r"[^\x00-\x1F\x7F:/]+")
        where |name: &str| !matches!(name, "." | "..") && name.trim_matches(' ') == name && !is_number(name.strip_prefix('-').unwrap_or(name));
    Key(named "a key such as `mainDb` or `main_db`: an ASCII letter, then ASCII letters, digits and single underscores between them", KEY);
    Label(named "a name such as `shop-api`, or a key such as `mainDb`", &format!("{NAME}|{KEY}"));
    Platform(named "a platform such as `linux/amd64` or `linux/arm64/v8`, in lowercase", "[a-z0-9]+(?:/[a-z0-9]+){1,2}")
        where |platform: &str| platform.split('/').all(|part| part.parse::<Kind>().is_err());
    VariableName(withheld "a variable name such as `LOG_LEVEL`: ASCII letters, digits and `_`, with no digit first", "[A-Za-z_][A-Za-z0-9_]*");
    TailscaleTag(named "a Tailscale tag such as `tag:server`: `tag:`, an ASCII letter, then ASCII letters, digits and hyphens", "tag:[A-Za-z][A-Za-z0-9-]*") like "tag:server";
    HeaderName(named "an HTTP header name such as `x-api-key`: ASCII letters, digits, `-` and `_`", "[A-Za-z0-9_-]+");
    ContainerVariable(withheld "a container's variable name such as `LOG_LEVEL`: any text without `=` and NUL", r"[^=\x00]+");
    Folder(withheld "a path such as `./apps/web`: relative, with no `..`, `://` or NUL", r"(?:[^/\x00][^\x00]*)?")
        where |path: &str| !path.contains("://") && Path::new(path).components().all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
    RoutePath(withheld "a path starting with one slash, such as `/api`, with no query, fragment or space", PATH) where |path: &str| parse_path(path).is_some();
    Email(named "an email address such as `ops@example.com`, with no name before it")
        where |address: &str| EmailAddress::parse_with_options(address, Options::default().without_display_text()).is_ok();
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

impl Hostname {
    pub fn wildcard_domain(&self) -> Option<&str> { self.0.strip_prefix("*.") }
}

impl UserName {
    pub(crate) fn is_portable(&self) -> bool {
        const LONGEST: usize = 32;
        self.0.len() <= LONGEST && !self.0.starts_with('-') && self.0.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    }

    pub(crate) fn is_service_account(&self) -> bool {
        match self.0.as_str() {
            "adm" | "backup" | "bin" | "chrony" | "daemon" | "dbus" | "dhcpcd" | "dnsmasq" | "ftp" | "fwupd-refresh" | "games" | "gnats" | "halt" | "http" | "irc" | "landscape" | "list" | "lp"
            | "lxd" | "mail" | "man" | "messagebus" | "news" | "nobody" | "nscd" | "operator" | "polkitd" | "pollinate" | "postfix" | "proxy" | "rpc" | "rpcuser" | "shutdown" | "sshd" | "sssd"
            | "sync" | "sys" | "syslog" | "tcpdump" | "tss" | "unbound" | "usbmux" | "uucp" | "uuidd" | "wwwrun" | "www-data" => true,
            name => name.starts_with('_') || name.starts_with("systemd-"),
        }
    }
}

impl Default for UserName {
    fn default() -> Self { Self("root".to_owned()) }
}

impl From<&Name> for Label {
    fn from(value: &Name) -> Self { Self(value.0.clone()) }
}

impl From<&Key> for Label {
    fn from(value: &Key) -> Self { Self(value.0.clone()) }
}

impl VariableName {
    pub const APP_PREFIX: &str = "ZIRBANA_APP_";

    pub(crate) fn scoped(app: &Name, key: &Key) -> Self { Self(format!("{}{}__{}", Self::APP_PREFIX, AsShoutySnakeCase(&app.0), AsShoutySnakeCase(&key.0))) }

    pub(crate) fn suffixed(&self, suffix: impl fmt::Display) -> Self { Self(format!("{self}_{suffix}")) }
}

impl From<&Key> for VariableName {
    fn from(value: &Key) -> Self { Self(format!("ZIRBANA_{}", AsShoutySnakeCase(&value.0))) }
}

impl Folder {
    pub(crate) fn normalized_path(&self) -> PathBuf { self.components().filter(|&component| component != Component::CurDir).collect() }

    pub fn join(&self, inner: &Self) -> Self { Self([self, inner].into_iter().flat_map(|folder| folder.0.split('/')).filter(|name| !matches!(*name, "" | ".")).join("/")) }

    pub fn parent(&self) -> Option<Self> { Path::parent(self)?.to_str().map(|parent| Self(parent.to_owned())) }
}

impl RoutePath {
    pub fn segments(&self) -> impl Iterator<Item = Cow<'_, [u8]>> { self.0.split('/').map(|segment| percent_decode_str(segment).into()) }
}

impl Deref for Folder {
    type Target = Path;

    fn deref(&self) -> &Path { Path::new(&self.0) }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Debug, derive_more::Deref, derive_more::From, derive_more::Into)]
#[debug("private text")]
#[deref(forward)]
#[serde(transparent)]
pub struct PrivateText(String);

macro_rules! endpoint {
    ($($name:ident($($scheme:literal)|+, $expected:literal) $(where $held:expr)?;)+) => {$(
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, Serialize, JsonSchema, derive_more::AsRef, derive_more::Debug, derive_more::Display, $crate::Rewrite)]
        #[schemars(with = "Url")]
        #[display("{}", redacted_url(_0))]
        #[debug("{self}")]
        pub struct $name(Url);

        impl FromStr for $name {
            type Err = InvalidValue;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                let url = Url::parse(text).map_err(|reason| InvalidValue::withheld(format!("{} ({reason})", $expected)))?;
                let held = [$($scheme),+].contains(&url.scheme()) $(&& ($held)(&url))?;
                held.then_some(Self(url)).ok_or_else(|| InvalidValue::withheld($expected))
            }
        }
    )+};
}

endpoint! {
    Endpoint("http" | "https", "an HTTP or HTTPS URL such as `https://otel.example.com:4318`");
    HttpsEndpoint("https", "an HTTPS URL such as `https://netbird.example.com/api`");
    BuildkitEndpoint("tcp" | "unix", "the address of a BuildKit server such as `tcp://builder.internal:1234` or `unix:///run/buildkit/buildkitd.sock`") where |url: &Url| {
        let is_hosted = url.host_str().is_some_and(|host| !host.is_empty());
        match url.scheme() {
            "unix" => !is_hosted && url.path().len() > 1,
            _ => is_hosted && url.port().is_some() && matches!(url.path(), "" | "/"),
        }
    };
}

impl BuildkitEndpoint {
    pub fn is_socket(&self) -> bool { self.0.scheme() == "unix" }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn python_identifier(word: &str) -> String {
    const RESERVED: &str = "and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with \
        yield";
    identifier(AsSnakeCase(word).to_string(), RESERVED)
}

pub fn csharp_identifier(name: String) -> String {
    const KEYWORDS: &str = "abstract as base bool break byte case catch char checked class const continue decimal default delegate do double else enum event explicit extern false finally fixed float \
        for foreach goto if implicit in int interface internal is lock long namespace new null object operator out override params private protected public readonly ref return sbyte sealed short \
        sizeof stackalloc static string struct switch this throw true try typeof uint ulong unchecked unsafe ushort using virtual void volatile while";
    match name {
        name if KEYWORDS.split(' ').any(|word| word == name) => format!("@{name}"),
        name if name.starts_with(char::is_alphabetic) => name,
        name => format!("_{name}"),
    }
}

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

pub(crate) fn parse_path(text: &str) -> Option<PathAndQuery> {
    let is_target = text.strip_prefix('/').is_some_and(|rest| !rest.starts_with('/') && !rest.contains(char::is_whitespace));
    text.parse::<PathAndQuery>().ok().filter(|path| is_target && path.as_str() == text)
}

pub(crate) fn domain() -> String {
    const LABEL: &str = "[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?";
    format!(r"{LABEL}(?:\.{LABEL})*")
}

fn is_number(text: &str) -> bool { text.bytes().all(|byte| byte.is_ascii_digit()) }

// --- [COMPOSITION] ---------------------------------------------------------------------

#[macro_export]
macro_rules! literal {
    (Id < $kind:ident > , $name:expr) => {
        $crate::reference::Id::<{ $crate::reference::Kind::$kind }>::parse_name($name).expect("a literal its kind's rule holds")
    };
    ($type:ident, $text:expr) => {
        $text.parse::<$crate::names::$type>().expect("a literal its type's rule holds")
    };
}
