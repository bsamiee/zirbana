use core::net::{IpAddr, Ipv6Addr, SocketAddr};
use core::{fmt, iter, num::NonZero, str::FromStr, time::Duration};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::env;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use docker_credential::{CredentialRetrievalError, DockerCredential};
use futures::{FutureExt, future::BoxFuture};
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use tokio::{task, time::timeout};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Credentials: fmt::Debug + Send + Sync {
    fn find<'lookup>(&'lookup self, host: &'lookup Host) -> BoxFuture<'lookup, Result<Option<Credential>, CredentialError>>;
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub struct Host(Cow<'static, str>);

impl Host {
    pub const DOCKER_HUB: Self = Self(Cow::Borrowed("docker.io"));
    pub const GITHUB: Self = Self(Cow::Borrowed("ghcr.io"));
    pub(crate) const DOCKER_HUB_MIRROR: Self = Self(Cow::Borrowed("mirror.gcr.io"));

    pub(crate) fn is_loopback(&self) -> bool { self.address().map_or_else(|| self.0.split(':').next() == Some("localhost"), |address| address.is_loopback()) }

    fn address(&self) -> Option<IpAddr> { self.0.parse::<SocketAddr>().map(|socket| socket.ip()).or_else(|_| self.0.trim_matches(['[', ']']).parse()).ok() }

    fn read(text: &str) -> Self {
        let name = text.to_ascii_lowercase();
        let socket = name.parse::<SocketAddr>().map(|socket| socket.to_string());
        let host = socket.or_else(|_| name.trim_matches(['[', ']']).parse::<Ipv6Addr>().map(|address| format!("[{address}]"))).unwrap_or(name);
        match host.as_str() {
            "index.docker.io" | "registry-1.docker.io" => Self::DOCKER_HUB,
            _ => Self(host.into()),
        }
    }
}

impl From<&Reference> for Host {
    fn from(reference: &Reference) -> Self { Self::read(reference.registry()) }
}

impl FromStr for Host {
    type Err = InvalidHost;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const REPOSITORY: &str = "library/image";
        let host = Self::read(text);
        let names_registry = || format!("{host}/{REPOSITORY}").parse::<Reference>().is_ok_and(|reference| reference.repository() == REPOSITORY);
        let has_valid_port = || host.0.split_once(':').is_none_or(|(_, port)| port.parse::<NonZero<u16>>().is_ok_and(|number| number.to_string() == port));
        (host.address().is_some() || names_registry() && has_valid_port()).then_some(host).ok_or_else(|| InvalidHost(text.to_owned()))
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
    pub fn basic(&self) -> (&str, &str) {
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

#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum CredentialError {
    #[error("the credential for registry `{host}` cannot be read from `{}` or Docker's `config.json`. Correct its entry or the helper it names", AuthConfig::VARIABLE)]
    DockerConfig { host: Host, source: Arc<io::Error> },
    #[error("no credential for registry `{host}` could be obtained")]
    Provider { host: Host, source: Arc<io::Error> },
}

impl CredentialError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::DockerConfig { .. } => ErrorKind::PermissionDenied,
            Self::Provider { source, .. } => source.kind(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    pub hosts: BTreeMap<Host, Credential>,
    pub document: Option<SecretString>,
    pub file: Option<PathBuf>,
}

impl AuthConfig {
    pub const VARIABLE: &str = "DOCKER_AUTH_CONFIG";

    pub fn user(home: &Path) -> Self {
        let folder = env::var_os("DOCKER_CONFIG").filter(|folder| !folder.is_empty()).map_or_else(|| home.join(".docker"), PathBuf::from);
        Self { hosts: BTreeMap::new(), document: env::var(Self::VARIABLE).ok().map(SecretString::from), file: Some(folder.join("config.json")) }
    }

    fn read(&self, host: &Host) -> io::Result<Option<Credential>> {
        let name = host.to_string();
        let addresses = iter::once("https://index.docker.io/v1/").filter(|_| *host == Host::DOCKER_HUB).chain([name.as_str()]);
        let document = self.document.iter().map(|document| Ok(Cow::Borrowed(document.expose_secret().as_bytes())));
        let file = self.file.iter().map(|file| fs_err::read(file).map(Cow::Owned)).filter(|read| !matches!(read, Err(absent) if absent.kind() == ErrorKind::NotFound));
        let login = |config: &[u8], address: &str| match docker_credential::get_credential_from_reader(config, address) {
            Ok(DockerCredential::UsernamePassword(user, password)) => Ok(Some(Credential::Password(user, password.into()))),
            Ok(DockerCredential::IdentityToken(token)) => Ok(Some(Credential::Identity(token.into()))),
            Err(CredentialRetrievalError::NoCredentialConfigured) => Ok(None),
            Err(CredentialRetrievalError::ConfigReadError) if config.is_empty() => Ok(None),
            Err(CredentialRetrievalError::HelperFailure { stdout, .. }) if matches!(stdout.trim(), "credentials not found" | "credentials not found in native keychain") => Ok(None),
            Err(CredentialRetrievalError::HelperFailure { helper, .. }) => Err(io::Error::other(format!("credential helper `{helper}` exited with a nonzero status"))),
            Err(unreadable) => Err(io::Error::other(unreadable)),
        };
        let find = |config: Cow<'_, [u8]>| addresses.clone().find_map(|address| login(&config, address).transpose()).transpose();
        document.chain(file).find_map(|config| config.and_then(find).transpose()).transpose()
    }
}

impl Credentials for AuthConfig {
    fn find<'lookup>(&'lookup self, host: &'lookup Host) -> BoxFuture<'lookup, Result<Option<Credential>, CredentialError>> {
        const HELPER_TIMEOUT: Duration = Duration::from_mins(2);
        async move {
            if let Some(credential) = self.hosts.get(host) {
                return Ok(Some(credential.clone()));
            }
            let (config, registry) = (self.clone(), host.clone());
            let read = async { timeout(HELPER_TIMEOUT, task::spawn_blocking(move || config.read(&registry))).await?? }.await;
            read.map_err(|source: io::Error| CredentialError::DockerConfig { host: host.clone(), source: Arc::new(source) })
        }
        .boxed()
    }
}
