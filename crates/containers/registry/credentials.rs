use core::error::Error;
use core::hash::{Hash, Hasher};
use core::net::{Ipv4Addr, Ipv6Addr};
use core::{fmt, iter, num::NonZero, str::FromStr, time::Duration};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::{borrow::Cow, collections::BTreeMap};
use std::{env, sync::Arc};

use docker_credential::{CredentialRetrievalError, DockerCredential};
use futures::{FutureExt, future::BoxFuture};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::{DeserializeAs, SerializeAs};
use tokio::{task, time::timeout};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REGISTRIES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Host {
    name: Name,
    port: Option<NonZero<u16>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
enum Name {
    Domain(Cow<'static, str>),
    Ipv4(Ipv4Addr),
    #[display("[{_0}]")]
    Ipv6(Ipv6Addr),
}

impl Host {
    pub const DOCKER_HUB: Self = Self { name: Name::Domain(Cow::Borrowed("docker.io")), port: None };

    fn read(text: &str) -> Option<Self> {
        let lowercase = text.to_ascii_lowercase();
        let address = match lowercase.as_str() {
            "index.docker.io" | "registry-1.docker.io" => "docker.io",
            address => address,
        };
        let (name, port) = match address.rsplit_once(':') {
            Some((name, port)) if name.ends_with(']') || !name.contains(':') => (name, Some(port.parse::<NonZero<u16>>().ok().filter(|number| number.to_string() == port)?)),
            Some(_) | None => (address, None),
        };
        let unbracketed = name.strip_prefix('[').and_then(|inner| inner.strip_suffix(']')).unwrap_or(name);
        let name = unbracketed.parse().map(Name::Ipv6).or_else(|_| name.parse().map(Name::Ipv4)).unwrap_or_else(|_| Name::Domain(name.to_owned().into()));
        Some(Self { name, port })
    }

    pub(crate) fn is_loopback(&self) -> bool {
        match &self.name {
            Name::Domain(name) => name == "localhost",
            Name::Ipv4(address) => address.is_loopback(),
            Name::Ipv6(address) => address.is_loopback(),
        }
    }
}

impl From<&Reference> for Host {
    fn from(reference: &Reference) -> Self {
        let registry = reference.registry();
        Self::read(registry).unwrap_or_else(|| Self { name: Name::Domain(registry.to_ascii_lowercase().into()), port: None })
    }
}

impl FromStr for Host {
    type Err = InvalidHost;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const REPOSITORY: &str = "library/image";
        let names_registry = || format!("{text}/{REPOSITORY}").parse::<Reference>().is_ok_and(|reference| reference.repository() == REPOSITORY);
        let host = Self::read(text).filter(|host| match host.name {
            Name::Domain(_) => names_registry(),
            Name::Ipv4(_) | Name::Ipv6(_) => true,
        });
        host.ok_or_else(|| InvalidHost(text.to_owned()))
    }
}

impl fmt::Display for Host {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.name)?;
        self.port.iter().try_for_each(|port| write!(out, ":{port}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is no registry host")]
pub struct InvalidHost(pub String);

// --- [LOGINS]

pub trait Credentials: fmt::Debug + Send + Sync {
    fn find<'lookup>(&'lookup self, host: &'lookup Host) -> BoxFuture<'lookup, Result<Option<Credential>, CredentialError>>;
}

#[derive(derive_more::Debug, Clone, Deserialize, Serialize)]
#[serde(remote = "Self")]
pub enum Credential {
    Password(#[debug(skip)] String, #[serde(serialize_with = "expose")] SecretString),
    Identity(#[serde(serialize_with = "expose")] SecretString),
}

impl SerializeAs<Self> for Credential {
    fn serialize_as<S: Serializer>(credential: &Self, serializer: S) -> Result<S::Ok, S::Error> { Self::serialize(credential, serializer) }
}

impl<'de> DeserializeAs<'de, Self> for Credential {
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { Self::deserialize(deserializer) }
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

impl Hash for Credential {
    fn hash<H: Hasher>(&self, state: &mut H) { self.basic().hash(state) }
}

impl From<&Credential> for RegistryAuth {
    fn from(credential: &Credential) -> Self {
        let (user, password) = credential.basic();
        Self::Basic(user.to_owned(), password.to_owned())
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum CredentialError {
    #[error("the credential for registry `{host}` cannot be read from `{}` or Docker's `config.json`. Correct its entry or the helper it names, or run `docker login {host}`", AuthConfig::VARIABLE)]
    DockerConfig { host: Host, source: Arc<io::Error> },
    #[error("no credential for registry `{host}` could be obtained")]
    Provider { host: Host, source: Arc<dyn Error + Send + Sync> },
}

// --- [DOCKER_CONFIG]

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
            match (self.hosts.get(host), &self.document, &self.file) {
                (Some(credential), ..) => Ok(Some(credential.clone())),
                (None, None, None) => Ok(None),
                (None, document, file) => {
                    let (config, registry) = (Self { document: document.clone(), file: file.clone(), ..Self::default() }, host.clone());
                    let read = async { timeout(HELPER_TIMEOUT, task::spawn_blocking(move || config.read(&registry))).await?? }.await;
                    read.map_err(|source: io::Error| CredentialError::DockerConfig { host: host.clone(), source: Arc::new(source) })
                }
            }
        }
        .boxed()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn expose<S: Serializer>(secret: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(secret.expose_secret()) }
