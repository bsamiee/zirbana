use core::{net::Ipv4Addr, str::FromStr, time::Duration};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::{borrow::Cow, collections::BTreeMap};
use std::{env, sync::Arc};

use docker_credential::{CredentialRetrievalError, DockerCredential};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use tokio::{task, time::timeout};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub struct Host(Cow<'static, str>);

impl Host {
    pub const DOCKER_HUB: Self = Self(Cow::Borrowed("docker.io"));

    pub(crate) fn is_loopback(&self) -> bool {
        let name = self.0.split(':').next().unwrap_or_default();
        name == "localhost" || name.parse::<Ipv4Addr>().is_ok_and(|address| address.is_loopback())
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
        let has_valid_port = text.rsplit_once(':').is_none_or(|(_, port)| !port.starts_with('0') && port.parse::<u16>().is_ok());
        let named = format!("{text}/{REPOSITORY}").parse::<Reference>().ok().filter(|reference| has_valid_port && reference.repository() == REPOSITORY);
        named.map(|reference| Self::from(&reference)).ok_or_else(|| InvalidHost(text.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is no registry host")]
pub struct InvalidHost(pub String);

#[derive(derive_more::Debug, Clone)]
pub enum Credential {
    Password(#[debug(skip)] String, SecretString),
    Identity(SecretString),
}

impl Credential {
    fn basic(&self) -> (&str, &str) {
        match self {
            Self::Password(user, password) => (user, password.expose_secret()),
            Self::Identity(token) => ("00000000-0000-0000-0000-000000000000", token.expose_secret()),
        }
    }
}

impl PartialEq for Credential {
    fn eq(&self, other: &Self) -> bool { self.basic() == other.basic() }
}

impl Eq for Credential {}

impl From<&Credential> for RegistryAuth {
    fn from(credential: &Credential) -> Self {
        let (user, password) = credential.basic();
        Self::Basic(user.to_owned(), password.to_owned())
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("the credential for registry `{host}` cannot be read from `{}` or Docker's `config.json`. Correct its entry or the helper it names, or run `docker login {host}`", AuthConfig::VARIABLE)]
pub struct CredentialError {
    pub host: Host,
    pub source: Arc<io::Error>,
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

    pub async fn find(&self, host: &Host) -> Result<Option<Credential>, CredentialError> {
        const PATIENCE: Duration = Duration::from_mins(2);
        match self.hosts.get(host) {
            Some(held) => Ok(Some(held.clone())),
            None if self.document.is_none() && self.file.is_none() => Ok(None),
            None => {
                let server = if *host == Host::DOCKER_HUB { "https://index.docker.io/v1/".to_owned() } else { host.to_string() };
                let config = Self { document: self.document.clone(), file: self.file.clone(), ..Self::default() };
                match timeout(PATIENCE, task::spawn_blocking(move || config.read_docker_config(&server))).await {
                    Ok(read) => read.map_err(io::Error::from).flatten(),
                    Err(_) => Err(ErrorKind::TimedOut.into()),
                }
                .map_err(|source| CredentialError { host: host.clone(), source: Arc::new(source) })
            }
        }
    }

    fn read_docker_config(&self, server: &str) -> io::Result<Option<Credential>> {
        let stated = self.document.iter().map(|document| Ok(Cow::Borrowed(document.expose_secret().as_bytes())));
        let saved = self.file.iter().map(|file| fs_err::read(file).map(Cow::Owned)).filter(|saved| !matches!(saved, Err(absent) if absent.kind() == ErrorKind::NotFound));
        let read = |document: Cow<'_, [u8]>| match docker_credential::get_credential_from_reader(document.as_ref(), server) {
            Ok(DockerCredential::UsernamePassword(user, password)) => Ok(Some(Credential::Password(user, password.into()))),
            Ok(DockerCredential::IdentityToken(token)) => Ok(Some(Credential::Identity(token.into()))),
            Err(CredentialRetrievalError::NoCredentialConfigured) => Ok(None),
            Err(CredentialRetrievalError::ConfigReadError) if document.is_empty() => Ok(None),
            Err(CredentialRetrievalError::HelperFailure { stdout, .. }) if stdout.starts_with("credentials not found") => Ok(None),
            Err(unread) => Err(io::Error::other(unread)),
        };
        stated.chain(saved).find_map(|document| document.and_then(read).transpose()).transpose()
    }
}
