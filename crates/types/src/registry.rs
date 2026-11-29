use core::str::FromStr;
use std::collections::BTreeMap;
use std::string::FromUtf8Error;

use base64::prelude::BASE64_STANDARD;
use base64::{DecodeError, Engine as _};
use itertools::{Either, Itertools as _};
use nonempty_collections::NEVec;
use nutype::nutype;
use oci_spec::distribution::{ParseError, Reference};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde_json::error::Category;
use serde_path_to_error::Path;
use serde_with::{DeserializeFromStr, MapPreventDuplicates, serde_as};

use crate::{Refusal, Rule};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const DOCKER_AUTH_CONFIG: &str = "DOCKER_AUTH_CONFIG";
pub(crate) const HUB_KEY: &str = "https://index.docker.io/v1/";

// --- [MODELS] --------------------------------------------------------------------------

#[nutype(validate(with = registered, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Display))]
pub struct Registry(String);

fn registered(host: &str) -> Result<(), Refusal> {
    match format!("{host}/zirbana").parse::<Reference>() {
        Ok(reference) if reference.registry() == host => Ok(()),
        Ok(_)
        | Err(
            ParseError::DigestInvalidFormat
            | ParseError::DigestInvalidLength
            | ParseError::DigestUnsupported
            | ParseError::NameContainsUppercase
            | ParseError::NameEmpty
            | ParseError::NameTooLong
            | ParseError::ReferenceInvalidFormat
            | ParseError::TagInvalidFormat,
        ) => Err(Refusal::Value { rule: Rule::Registry, found: host.to_owned() }),
    }
}

impl From<&Reference> for Registry {
    #[expect(clippy::expect_used, reason = "A parsed reference names a registry its own grammar holds, `index.docker.io` already read as `docker.io`")]
    fn from(value: &Reference) -> Self { Self::try_new(value.registry()).expect("a registry of a parsed reference") }
}

#[derive(Debug, Clone)]
pub struct Credential {
    user: String,
    token: SecretString,
}

impl Credential {
    #[must_use]
    pub fn user(&self) -> &str { &self.user }

    #[must_use]
    pub const fn token(&self) -> &SecretString { &self.token }
}

impl PartialEq for Credential {
    fn eq(&self, other: &Self) -> bool { self.user == other.user && self.token.expose_secret() == other.token.expose_secret() }
}

impl Eq for Credential {}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthConfig {
    pub auths: BTreeMap<Registry, Credential>,
}

impl FromStr for AuthConfig {
    type Err = AuthConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        const HUB: &str = "docker.io";
        #[derive(DeserializeFromStr, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
        enum Key {
            #[display("{HUB_KEY}")]
            Hub,
            #[display("{HUB}")]
            Bare,
            #[display("{_0}")]
            Host(String),
        }
        impl FromStr for Key {
            type Err = !;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Ok(match s {
                    HUB_KEY => Self::Hub,
                    HUB => Self::Bare,
                    host => Self::Host(host.to_owned()),
                })
            }
        }
        #[serde_as]
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Written {
            #[serde(default)]
            #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
            auths: BTreeMap<Key, Entry>,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Entry {
            auth: SecretString,
        }
        let keyed = |key: &Key| {
            let host = match key {
                Key::Hub => Registry::try_new(HUB),
                Key::Bare => Err(Refusal::Value { rule: Rule::Registry, found: HUB.to_owned() }),
                Key::Host(written) => Registry::try_new(written.as_str()),
            };
            host.map_err(Unpaired::Host)
        };
        let paired = |Entry { auth }: Entry| match BASE64_STANDARD.decode(auth.expose_secret()).map(String::from_utf8) {
            Ok(Ok(text)) => {
                let text = SecretString::from(text);
                let pair = text.expose_secret().split_once(':').filter(|(user, token)| !user.is_empty() && !token.is_empty());
                pair.map(|(user, token)| Credential { user: user.to_owned(), token: SecretString::from(token) }).ok_or(Unpaired::Pair)
            }
            Ok(Err(FromUtf8Error { .. })) => Err(Unpaired::Utf8),
            Err(DecodeError::InvalidByte(_, _) | DecodeError::InvalidLength(_) | DecodeError::InvalidLastSymbol(_, _) | DecodeError::InvalidPadding) => Err(Unpaired::Base64),
        };
        let written = serde_path_to_error::deserialize::<_, Written>(&mut serde_json::Deserializer::from_str(s));
        let Written { auths } = written.map_err(|error| AuthConfigError::Unread { path: error.path().clone(), category: error.inner().classify() })?;
        let (held, refused) = auths.into_iter().partition_map::<BTreeMap<_, _>, Vec<_>, _, _, _>(|(key, entry)| match keyed(&key).and_then(|host| Ok((host, paired(entry)?))) {
            Ok(pair) => Either::Left(pair),
            Err(reason) => Either::Right((key.to_string(), reason)),
        });
        NEVec::try_from_vec(refused).map_or(Ok(Self { auths: held }), |refused| Err(AuthConfigError::Refused(refused)))
    }
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unpaired {
    #[error(transparent)]
    Host(Refusal),
    #[error("an `auth` that is no standard base64")]
    Base64,
    #[error("an `auth` that is no UTF-8")]
    Utf8,
    #[error("an `auth` that is no `<user>:<token>` with both parts")]
    Pair,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum AuthConfigError {
    #[error(
        "`{}` holds no Docker auth config: {} at `{path}`",
        DOCKER_AUTH_CONFIG,
        match category {
            Category::Io => "an unread byte",
            Category::Syntax => "text that is no JSON",
            Category::Data => "a value of another shape",
            Category::Eof => "text that ends early",
        }
    )]
    Unread { path: Path, category: Category },
    #[error("`{}` holds no Docker auth config: {}", DOCKER_AUTH_CONFIG, _0.iter().format_with("; ", |(key, reason), write| write(&format_args!("{reason} at `auths.{key}`"))))]
    Refused(NEVec<(String, Unpaired)>),
}
