//! Names a writer chooses, and the identity a document gives each thing it declares.

use core::marker::ConstParamTy;
use core::net::{AddrParseError, IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::str::FromStr;
use std::path::{Component, Path, PathBuf};

use nutype::nutype;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::DeserializeFromStr;

use crate::{Refusal, Rule};

/// A name a writer chose for one thing of a backend, which becomes a host name of a route, a unit name, and a label.
///
/// A refused name decodes to its refusal alone, through its `FromStr`, where nutype's own decode appends the type's name.
#[nutype(validate(with = named, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Name(String);

/// Whether `name` is a lowercase letter and the rest of a label with no two hyphens in a row, which a member refusing `--` would refuse at a later
/// growth step and a certificate authority refuses past punycode (decision 92), where a domain's labels keep `--` (decision 142).
fn named(name: &str) -> Result<(), Refusal> {
    match name.as_bytes() {
        [b'a'..=b'z', rest @ ..] if labelled(rest) && !name.contains("--") => Ok(()),
        [] | [_, ..] => Err(Refusal::Value { rule: Rule::Name, found: name.to_owned() }),
    }
}

/// Whether the characters of a label after its first are lowercase letters, digits, and inner hyphens, 63 characters at most with the first.
fn labelled(rest: &[u8]) -> bool { rest.len() < 63 && rest.last() != Some(&b'-') && rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')) }

/// Whether `text` is labels joined by `.`, each a lowercase letter or digit and then the rest of a label, 253 characters in all (decision 142).
fn dotted(text: &str) -> bool { text.len() <= 253 && text.split('.').all(|label| matches!(label.as_bytes(), [b'a'..=b'z' | b'0'..=b'9', rest @ ..] if labelled(rest))) }

/// A domain, or labels under a zone's domain, as a route's `subdomain` holds them (decisions 142 and 176).
///
/// A refused domain decodes to its refusal alone, through its `FromStr`, where nutype's own decode appends the type's name.
#[nutype(validate(with = domained, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Domain(String);

fn domained(domain: &str) -> Result<(), Refusal> { dotted(domain).ok_or_else(|| Refusal::Value { rule: Rule::Domain, found: domain.to_owned() }) }

/// Where an owned machine is reached: an IP address, or a host name by the domain label rule (decision 186).
#[nutype(validate(with = hosted, error = Refusal), derive(Debug, Clone, PartialEq, Eq, AsRef, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Host(String);

fn hosted(host: &str) -> Result<(), Refusal> {
    match host.parse::<IpAddr>() {
        Ok(_) => Ok(()),
        Err(AddrParseError { .. }) if dotted(host) => Ok(()),
        Err(AddrParseError { .. }) => Err(Refusal::Value { rule: Rule::Host, found: host.to_owned() }),
    }
}

/// Where a browser's request comes from, as a bucket's `cors` lists it: `*`, or a scheme, `://`, and a host with an optional `:<port>`, an IPv6
/// address in brackets (decision 466).
#[nutype(validate(with = originated, error = Refusal), derive(Debug, Clone, PartialEq, Eq, AsRef, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Origin(String);

fn originated(origin: &str) -> Result<(), Refusal> {
    let scheme = |scheme: &str| matches!(scheme.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', rest @ ..] if rest.iter().all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(byte)));
    let host = |host: &str| match (host.strip_prefix('[').and_then(|address| address.strip_suffix(']')), host.parse::<Ipv4Addr>()) {
        (Some(address), Ok(_) | Err(AddrParseError { .. })) => address.parse::<Ipv6Addr>().is_ok(),
        (None, Ok(_)) => true,
        (None, Err(AddrParseError { .. })) => dotted(host),
    };
    let port = |digits: &str| digits.bytes().all(|byte| byte.is_ascii_digit()) && digits.parse::<NonZero<u16>>().is_ok();
    let located = |rest: &str| match rest.rsplit_once(':') {
        Some((named, digits)) if port(digits) => host(named),
        Some(_) | None => host(rest),
    };
    (origin == "*" || origin.split_once("://").is_some_and(|(named, rest)| scheme(named) && located(rest))).ok_or_else(|| Refusal::Value { rule: Rule::Origin, found: origin.to_owned() })
}

/// A key an app chose for a need or a setting: a letter, then letters and digits, of any length, since it becomes a variable name and a field of the accessor,
/// other than `toJSON`, which a field of TypeScript's record would shadow its prototype's `toJSON` by, printing every secret (decision 500).
#[nutype(validate(with = keyed, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Key(String);

fn keyed(key: &str) -> Result<(), Refusal> {
    match key.as_bytes() {
        [first, rest @ ..] if first.is_ascii_alphabetic() && rest.iter().all(u8::is_ascii_alphanumeric) && key != "toJSON" => Ok(()),
        [] | [_, ..] => Err(Refusal::Value { rule: Rule::Key, found: key.to_owned() }),
    }
}

/// A folder inside its app's folder, as a request's `structure` names one: a relative path with no `..` component, since a path from `/` or
/// through `..` names another app's folder or none (decision 549).
#[nutype(validate(with = inside, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deref, TryFrom))]
pub struct Folder(PathBuf);

fn inside(folder: &Path) -> Result<(), Refusal> {
    let refused = || Refusal::Value { rule: Rule::Folder, found: folder.display().to_string() };
    folder.components().all(|component| matches!(component, Component::Normal(_) | Component::CurDir)).ok_or_else(refused)
}

/// Kind of a thing a document declares, whose word opens its identity.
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

/// A secret an instance's containers read, which the engine generates once and the store keeps under its word, the one word of it the catalog
/// and the store agree on (decisions 266, 286, and 455).
///
/// Its words also name the two halves of a bucket share's key in its record (decision 537).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Generated {
    /// Password of the instance's superuser or admin user.
    Password,
    /// Key id of SeaweedFS's admin identity, or of a bucket share's.
    AccessKeyId,
    /// Secret of SeaweedFS's admin identity, or of a bucket share's.
    SecretAccessKey,
    /// SeaweedFS's key-encryption key.
    KeyEncryptionKey,
}

/// The name no identity of a kind takes: an environment's `local`, whose daemons hold labels of this computer's (decision 145), and an app's `pg`,
/// since PostgreSQL reserves each role beginning `pg_` and its unnamed requests' roles begin `<app>_` (decision 365).
pub(crate) const fn reserved(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Environment => Some("local"),
        Kind::App => Some("pg"),
        Kind::Container | Kind::Daemon | Kind::Machine | Kind::Instance => None,
    }
}

/// Identity of one thing of one kind, written `<kind>:<name>`: the kind is part of the type, so a daemon's identity never stands where a container's is wanted.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, JsonSchema, derive_more::Display)]
#[schemars(with = "String", rename = "Id_{KIND}", extend("x-zirbana" = { "kind": KIND.to_string() }))]
#[display("{KIND}:{name}")]
pub struct Id<const KIND: Kind> {
    pub name: Name,
}

impl<const KIND: Kind> FromStr for Id<KIND> {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once(':').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            Some((Ok(kind), name)) if kind == KIND && reserved(KIND).is_none_or(|word| word != name) => Name::try_new(name).map(|name| Self { name }),
            Some((Ok(_) | Err(_), _)) | None => Err(Refusal::Value { rule: Rule::Identity(KIND), found: s.to_owned() }),
        }
    }
}

/// Identity of a zone, written `zone:<domain>`, its domain refused as the whole text it was read from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, JsonSchema, derive_more::Display)]
#[schemars(with = "String", extend("x-zirbana" = { "kind": "zone" }))]
#[display("zone:{domain}")]
pub struct ZoneId {
    pub domain: Domain,
}

impl FromStr for ZoneId {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.strip_prefix("zone:").map(Domain::try_new) {
            Some(Ok(domain)) => Ok(Self { domain }),
            // The domain's own refusal names the domain alone, where the zone's names all it states.
            Some(Err(_)) | None => Err(Refusal::Value { rule: Rule::Zone, found: s.to_owned() }),
        }
    }
}

/// A process of an app, by the app's identity and the process's name, which the `app` builder attaches to each row it returns.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("process `{process}` of `{app}`")]
pub struct ProcessReference {
    /// The app that declares it.
    pub app: Id<{ Kind::App }>,
    /// Its name under that app's `processes`.
    #[schemars(with = "String")]
    pub process: Name,
}

/// Identity of a key an app states, under `needs` or `settings`, written `<app>.<key>`, or of a queue the backend owns, under its name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Owner {
    #[display("{}.{key}", app.name)]
    App { app: Id<{ Kind::App }>, key: Key },
    #[display("{name}")]
    Backend { name: Name },
}
