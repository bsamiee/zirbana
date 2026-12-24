use core::fmt;
use core::num::NonZero;
use core::str::FromStr;
use std::borrow::Cow;
use std::collections::BTreeMap;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::error::Category;
use serde_path_to_error::Path;
use serde_with::{MapPreventDuplicates, serde_as};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub struct Host(Cow<'static, str>);

impl Host {
    pub const DOCKER_HUB: Self = Self(Cow::Borrowed("docker.io"));
    pub(crate) const GOOGLE_MIRROR: Self = Self(Cow::Borrowed("mirror.gcr.io"));
}

impl From<&Reference> for Host {
    fn from(reference: &Reference) -> Self {
        let host = reference.registry().to_ascii_lowercase();
        if host == "index.docker.io" { Self::DOCKER_HUB } else { Self(host.into()) }
    }
}

impl FromStr for Host {
    type Err = InvalidHost;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let ported = text.ends_with(']') || text.rsplit_once(':').is_none_or(|(_, port)| !port.starts_with('0') && port.parse::<NonZero<u16>>().is_ok());
        let named = !text.bytes().any(|byte| byte.is_ascii_uppercase()) && format!("{text}/a").parse::<Reference>().is_ok_and(|reference| reference.registry() == text);
        (ported && named).then(|| Self(text.to_owned().into())).ok_or_else(|| InvalidHost(text.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is no registry host")]
pub struct InvalidHost(pub String);

#[derive(Debug, Clone)]
pub struct Credential {
    user: Option<String>,
    token: SecretString,
}

impl Credential {
    #[must_use]
    pub const fn new(user: String, token: SecretString) -> Self { Self { user: Some(user), token } }

    #[must_use]
    pub const fn bearer(token: SecretString) -> Self { Self { user: None, token } }

    #[must_use]
    pub fn user(&self) -> Option<&str> { self.user.as_deref() }

    #[must_use]
    pub const fn token(&self) -> &SecretString { &self.token }

    #[must_use]
    pub fn auth(&self) -> RegistryAuth {
        let token = self.token.expose_secret().to_owned();
        match &self.user {
            Some(user) => RegistryAuth::Basic(user.clone(), token),
            None => RegistryAuth::Bearer(token),
        }
    }
}

impl PartialEq for Credential {
    fn eq(&self, other: &Self) -> bool { self.user == other.user && self.token.expose_secret() == other.token.expose_secret() }
}

impl Eq for Credential {}

#[derive(Clone, PartialEq, Eq)]
pub struct HostCredential {
    pub host: Host,
    pub credential: Credential,
}

impl fmt::Debug for HostCredential {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("HostCredential").field("host", &self.host).finish_non_exhaustive() }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthConfig {
    pub auths: BTreeMap<Host, Credential>,
}

impl AuthConfig {
    pub const VARIABLE: &str = "DOCKER_AUTH_CONFIG";
}

impl FromStr for AuthConfig {
    type Err = CredentialError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const DOCKER_HUB: &str = "https://index.docker.io/v1/";
        #[serde_as]
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Document {
            #[serde(default)]
            #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
            auths: BTreeMap<String, Entry>,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Entry {
            auth: SecretString,
        }
        let hosted = |key: &str| match key.parse::<Host>() {
            _ if key == DOCKER_HUB => Ok(Host::DOCKER_HUB),
            Ok(host) if host == Host::DOCKER_HUB => Err(InvalidHost(key.to_owned())),
            host => host,
        };
        let decoded = |Entry { auth }: Entry| {
            let bytes = BASE64_STANDARD.decode(auth.expose_secret()).map_err(|_| InvalidCredential::Base64)?;
            let pair = SecretString::from(String::from_utf8(bytes).map_err(|_| InvalidCredential::Utf8)?);
            pair.expose_secret()
                .split_once(':')
                .filter(|(user, token)| !user.is_empty() && !token.is_empty())
                .map(|(user, token)| Credential::new(user.to_owned(), SecretString::from(token)))
                .ok_or(InvalidCredential::Pair)
        };
        let mut json = serde_json::Deserializer::from_str(text);
        let Document { auths } = serde_path_to_error::deserialize(&mut json)
            .map_err(|error: serde_path_to_error::Error<serde_json::Error>| CredentialError::Document { path: error.path().clone(), category: error.inner().classify() })?;
        json.end().map_err(|error| CredentialError::Document { path: serde_path_to_error::Track::new().path(), category: error.classify() })?;
        let (held, refused) =
            auths.into_iter().partition_map::<BTreeMap<_, _>, Vec<_>, _, _, _>(|(key, entry)| match hosted(&key).map_err(InvalidCredential::from).and_then(|host| Ok((host, decoded(entry)?))) {
                Ok(pair) => Either::Left(pair),
                Err(reason) => Either::Right((key, reason)),
            });
        NEVec::try_from_vec(refused).map_or(Ok(Self { auths: held }), |refused| Err(CredentialError::Entries(refused)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidCredential {
    #[error(transparent)]
    Host(#[from] InvalidHost),
    #[error("an `auth` that is no standard base64")]
    Base64,
    #[error("an `auth` that is no UTF-8")]
    Utf8,
    #[error("an `auth` that is no `<user>:<token>` with both parts")]
    Pair,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum CredentialError {
    #[error(
        "the Docker auth config holds {} at `{path}`",
        match category {
            Category::Io => "an unread byte",
            Category::Syntax => "text that is no JSON",
            Category::Data => "a value of another shape",
            Category::Eof => "text that ends early",
        }
    )]
    Document { path: Path, category: Category },
    #[error("the Docker auth config holds {}", _0.iter().format_with("; ", |(key, reason), write| write(&format_args!("{reason} at `auths.{key}`"))))]
    Entries(NEVec<(String, InvalidCredential)>),
}
