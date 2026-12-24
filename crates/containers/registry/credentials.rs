use core::fmt;
use core::num::NonZero;
use core::str::FromStr;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::env;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use docker_credential::{CredentialRetrievalError, DockerCredential};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use tokio::task;

use crate::errors::RegistryError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub struct Host(Cow<'static, str>);

impl Host {
    pub const DOCKER_HUB: Self = Self(Cow::Borrowed("docker.io"));
    pub(crate) const GOOGLE_MIRROR: Self = Self(Cow::Borrowed("mirror.gcr.io"));
}

impl From<&Reference> for Host {
    fn from(reference: &Reference) -> Self {
        match reference.registry().to_ascii_lowercase() {
            hub if hub == "index.docker.io" => Self::DOCKER_HUB,
            host => Self(host.into()),
        }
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
pub enum Credential {
    Password(String, SecretString),
    Identity(SecretString),
    Bearer(SecretString),
}

impl Credential {
    fn parts(&self) -> (Option<&str>, bool, &str) {
        match self {
            Self::Password(user, password) => (Some(user), false, password.expose_secret()),
            Self::Identity(token) => (None, true, token.expose_secret()),
            Self::Bearer(token) => (None, false, token.expose_secret()),
        }
    }
}

impl PartialEq for Credential {
    fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
}

impl Eq for Credential {}

impl From<DockerCredential> for Credential {
    fn from(held: DockerCredential) -> Self {
        match held {
            DockerCredential::UsernamePassword(user, password) => Self::Password(user, password.into()),
            DockerCredential::IdentityToken(token) => Self::Identity(token.into()),
        }
    }
}

impl From<&Credential> for RegistryAuth {
    fn from(credential: &Credential) -> Self {
        const AZURE_TOKEN_USER: &str = "00000000-0000-0000-0000-000000000000";
        match credential {
            Credential::Password(user, password) => Self::Basic(user.clone(), password.expose_secret().to_owned()),
            Credential::Identity(token) => Self::Basic(AZURE_TOKEN_USER.to_owned(), token.expose_secret().to_owned()),
            Credential::Bearer(token) => Self::Bearer(token.expose_secret().to_owned()),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct HostCredential {
    pub host: Host,
    pub credential: Credential,
}

impl fmt::Debug for HostCredential {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("HostCredential").field("host", &self.host).finish_non_exhaustive() }
}

#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    pub hosts: BTreeMap<Host, Credential>,
    pub document: Option<SecretString>,
    pub file: Option<PathBuf>,
}

impl AuthConfig {
    pub const VARIABLE: &str = "DOCKER_AUTH_CONFIG";

    #[must_use]
    pub fn user(home: &Path) -> Self {
        let folder = env::var_os("DOCKER_CONFIG").map_or_else(|| home.join(".docker"), PathBuf::from);
        Self { file: Some(folder.join("config.json")), ..Self::default() }
    }

    pub async fn find(&self, host: &Host) -> Result<Option<Credential>, RegistryError> {
        if let Some(held) = self.hosts.get(host) {
            return Ok(Some(held.clone()));
        }
        let server = if *host == Host::DOCKER_HUB { "https://index.docker.io/v1/".to_owned() } else { host.to_string() };
        let (document, file) = (self.document.clone(), self.file.clone());
        let searched = task::spawn_blocking(move || {
            let saved = file.map(fs_err::read).transpose().or_else(|unread| if unread.kind() == ErrorKind::NotFound { Ok(None) } else { Err(unread) })?;
            let documents = document.map(|text| text.expose_secret().as_bytes().to_vec()).into_iter().chain(saved);
            Ok::<_, io::Error>(documents.map(|bytes| search(&bytes, &server)).find_map(Result::transpose).transpose())
        });
        searched.await.map_err(io::Error::from)??.map_err(|source| RegistryError::Credential { host: host.clone(), source })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn search(document: &[u8], server: &str) -> Result<Option<Credential>, CredentialRetrievalError> {
    match docker_credential::get_credential_from_reader(document, server) {
        Err(CredentialRetrievalError::NoCredentialConfigured) => Ok(None),
        Err(CredentialRetrievalError::HelperFailure { stdout, .. }) if stdout.starts_with("credentials not found") => Ok(None),
        found => found.map(Credential::from).map(Some),
    }
}
