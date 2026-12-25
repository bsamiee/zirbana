use core::net::{IpAddr, SocketAddr};
use core::str::FromStr;
use core::time::Duration;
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
use tokio::time::timeout;

use crate::errors::RegistryError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub struct Host(Cow<'static, str>);

impl Host {
    pub const DOCKER_HUB: Self = Self(Cow::Borrowed("docker.io"));
    pub(crate) const GOOGLE_MIRROR: Self = Self(Cow::Borrowed("mirror.gcr.io"));

    pub(crate) fn is_loopback(&self) -> bool {
        let address = self.0.parse::<SocketAddr>().map(|socket| socket.ip()).or_else(|_| self.0.trim_matches(['[', ']']).parse::<IpAddr>());
        address.map_or_else(|_| self.0.split(':').next() == Some("localhost"), |found| found.is_loopback())
    }
}

impl From<&Reference> for Host {
    fn from(reference: &Reference) -> Self {
        match reference.registry().to_ascii_lowercase() {
            hub if matches!(hub.as_str(), "docker.io" | "index.docker.io" | "registry-1.docker.io") => Self::DOCKER_HUB,
            host => Self(host.into()),
        }
    }
}

impl FromStr for Host {
    type Err = InvalidHost;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const REPOSITORY: &str = "library/image";
        let is_ported = text.rsplit_once(':').is_none_or(|(_, port)| !port.starts_with('0') && port.parse::<u16>().is_ok());
        let named = format!("{text}/{REPOSITORY}").parse::<Reference>().ok().filter(|reference| is_ported && reference.repository() == REPOSITORY);
        named.map(|reference| Self::from(&reference)).ok_or_else(|| InvalidHost(text.to_owned()))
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

impl PartialEq for Credential {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Password(user, password), Self::Password(name, secret)) => user == name && password.expose_secret() == secret.expose_secret(),
            (Self::Identity(token), Self::Identity(secret)) | (Self::Bearer(token), Self::Bearer(secret)) => token.expose_secret() == secret.expose_secret(),
            _ => false,
        }
    }
}

impl Eq for Credential {}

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

#[derive(derive_more::Debug, Clone, PartialEq, Eq)]
pub struct HostCredential {
    pub host: Host,
    #[debug(skip)]
    pub credential: Credential,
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
        let folder = env::var_os("DOCKER_CONFIG").filter(|folder| !folder.is_empty()).map_or_else(|| home.join(".docker"), PathBuf::from);
        Self { hosts: BTreeMap::new(), document: env::var(Self::VARIABLE).ok().map(SecretString::from), file: Some(folder.join("config.json")) }
    }

    pub async fn find(&self, host: &Host) -> Result<Option<HostCredential>, RegistryError> {
        let stated = match (self.hosts.get(host), &self.document) {
            (Some(held), _) => Ok(Some(held.clone())),
            (None, Some(document)) => search(document.expose_secret().as_bytes().to_vec(), host, None).await,
            (None, None) => Ok(None),
        };
        let found = match (stated, &self.file) {
            (answer @ Ok(Some(_)), _) | (answer, None) => answer,
            (answer, Some(file)) => match (answer, saved(file, host).await) {
                (_, Ok(Some(held))) => Ok(Some(held)),
                (Err(unread), _) | (_, Err(unread)) => Err(unread),
                (Ok(_), Ok(None)) => Ok(None),
            },
        };
        Ok(found?.map(|credential| HostCredential { host: host.clone(), credential }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn saved(file: &Path, host: &Host) -> Result<Option<Credential>, RegistryError> {
    match fs_err::tokio::read(file).await {
        Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(None),
        saved => search(saved?, host, Some(file)).await,
    }
}

async fn search(document: Vec<u8>, host: &Host, file: Option<&Path>) -> Result<Option<Credential>, RegistryError> {
    const PATIENCE: Duration = Duration::from_mins(2);
    let hub = (*host == Host::DOCKER_HUB).then(|| "https://index.docker.io/v1/".to_owned());
    let mut servers = hub.into_iter().chain([host.to_string()]);
    let searching = task::spawn_blocking(move || servers.find_map(|server| read(&document, &server).transpose()).transpose());
    let found = match timeout(PATIENCE, searching).await {
        Ok(ended) => ended.map_err(io::Error::from)?,
        Err(_) => Err(CredentialRetrievalError::HelperCommunicationError),
    };
    found.map_err(|source| RegistryError::Credential { host: host.clone(), file: file.map(Box::from), source })
}

fn read(document: &[u8], server: &str) -> Result<Option<Credential>, CredentialRetrievalError> {
    match docker_credential::get_credential_from_reader(document, server) {
        Err(CredentialRetrievalError::NoCredentialConfigured) => Ok(None),
        Err(CredentialRetrievalError::ConfigReadError) if document.trim_ascii().is_empty() => Ok(None),
        Err(CredentialRetrievalError::HelperFailure { stdout, .. }) if stdout.starts_with("credentials not found") => Ok(None),
        Err(unread) => Err(unread),
        Ok(DockerCredential::UsernamePassword(_, secret) | DockerCredential::IdentityToken(secret)) if secret.is_empty() => Ok(None),
        Ok(DockerCredential::UsernamePassword(user, password)) => Ok(Some(Credential::Password(user, password.into()))),
        Ok(DockerCredential::IdentityToken(token)) => Ok(Some(Credential::Identity(token.into()))),
    }
}
