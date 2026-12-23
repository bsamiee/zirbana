use core::fmt;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use aws_types::SdkConfig;
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::OnceCell;
use zirbana::names::VariableName;
use zirbana::provider;
use zirbana::provider::incus::Endpoint;
use zirbana_accounts::aws::AccessKey;
use zirbana_accounts::{ProviderError, aws, azure, cloudflare, digitalocean, google, hostinger, incus};
use zirbana_dns::DnsError;
use zirbana_mesh_networks::tailscale;
use zirbana_secret_stores::SecretStoreError;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod compute;
mod costs;
pub mod credentials;
mod databases;
mod dns;
mod networks;
mod object_storage;
pub mod requirements;
mod secrets;

pub use compute::AssetDetails;
pub use costs::BillingScope;
pub use secrets::Secrets;

use self::credentials::{CredentialSets, Secret, credential_variable};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("{target} needs {credential}")]
    MissingCredential { target: String, credential: Secret },
    #[error("{target} has no {missing}")]
    Unavailable { target: String, missing: &'static str },
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error(transparent)]
    Dns(#[from] DnsError),
    #[error(transparent)]
    Secrets(#[from] SecretStoreError),
}

impl AccountError {
    #[must_use]
    pub const fn rejected(&self) -> bool {
        match self {
            Self::Dns(source) => source.rejected(),
            Self::Provider(source) | Self::Secrets(SecretStoreError::Provider(source)) => source.rejected(),
            Self::MissingCredential { .. } | Self::Unavailable { .. } | Self::Secrets(SecretStoreError::Missing { .. } | SecretStoreError::OtherScope { .. }) => true,
        }
    }

    #[must_use]
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Dns(source) => source.status(),
            Self::Provider(source) | Self::Secrets(SecretStoreError::Provider(source)) => source.status(),
            Self::MissingCredential { .. } | Self::Unavailable { .. } | Self::Secrets(SecretStoreError::Missing { .. } | SecretStoreError::OtherScope { .. }) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Accounts {
    names: Arc<BTreeMap<String, SecretString>>,
    native: bool,
    prefix: Option<VariableName>,
    clients: Arc<Clients>,
    scopes: Arc<Mutex<BTreeMap<Option<VariableName>, Arc<Clients>>>>,
}

#[derive(Debug, Default)]
struct Clients {
    aws: Mutex<BTreeMap<Option<String>, Arc<OnceCell<SdkConfig>>>>,
    azure: OnceLock<azure::Client>,
    azure_skus: zirbana_compute::offers::azure::Skus,
    cloudflare: OnceLock<cloudflare::Client>,
    digitalocean: OnceLock<digitalocean::Client>,
    google: OnceLock<google::Client>,
    hostinger: OnceLock<hostinger::Client>,
    incus: Mutex<BTreeMap<(Endpoint, String), Arc<OnceLock<incus::Client>>>>,
    tailscale: OnceLock<tailscale::Client>,
}

impl Accounts {
    #[must_use]
    pub fn new(names: &BTreeMap<String, SecretString>, native: bool) -> Self {
        let clients = Arc::default();
        let scopes = Arc::new(Mutex::new([(None, Arc::clone(&clients))].into()));
        Self { names: Arc::new(names.clone()), native, prefix: None, clients, scopes }
    }

    #[must_use]
    pub fn scope(&self, prefix: Option<&VariableName>) -> Self {
        let clients = Arc::clone(self.scopes.lock().unwrap_or_else(PoisonError::into_inner).entry(prefix.cloned()).or_default());
        Self { prefix: prefix.cloned(), clients, ..self.clone() }
    }

    #[must_use]
    pub const fn prefix(&self) -> Option<&VariableName> { self.prefix.as_ref() }

    pub fn keys<const N: usize>(&self, sets: CredentialSets, target: impl fmt::Display) -> Result<[&str; N], AccountError> {
        sets.iter().filter_map(|names| <&[&str; N]>::try_from(names).ok()).find_map(|names| names.try_map(|name| self.value(name))).ok_or_else(|| self.missing(sets, target))
    }

    pub fn token(&self, sets: CredentialSets, target: impl fmt::Display) -> Result<&str, AccountError> { self.keys(sets, target).map(|[token]| token) }

    pub async fn aws(&self, region: &str, target: impl fmt::Display) -> Result<SdkConfig, AccountError> { self.aws_in(Some(region), target).await }

    async fn aws_in(&self, region: Option<&str>, target: impl fmt::Display) -> Result<SdkConfig, AccountError> {
        let slot = Arc::clone(self.clients.aws.lock().unwrap_or_else(PoisonError::into_inner).entry(region.map(str::to_owned)).or_default());
        slot.get_or_try_init(async || {
            let configured = credentials::AWS.iter().flatten().any(|name| self.value(name).is_some());
            let key = (configured || !self.is_native()).then(|| self.keys(credentials::AWS, target)).transpose()?.map(|[id, secret]| AccessKey {
                id,
                secret,
                session_token: self.value(credentials::AWS_SESSION_TOKEN),
            });
            Ok(aws::connect(key, region).await)
        })
        .await
        .cloned()
    }

    pub fn azure(&self, target: impl fmt::Display) -> Result<azure::Client, AccountError> {
        self.clients
            .azure
            .get_or_try_init(|| {
                let credential = match [credentials::AZURE_ACCESS_TOKEN, credentials::AZURE_TENANT_ID, credentials::AZURE_CLIENT_ID, credentials::AZURE_CLIENT_SECRET].map(|name| self.value(name)) {
                    [Some(token), ..] => azure::Credential::AccessToken(token),
                    [None, Some(tenant), Some(client), Some(secret)] => azure::Credential::ClientSecret { tenant, client, secret },
                    [None, None, None, None] if self.is_native() => azure::Credential::Environment,
                    _ => return Err(self.missing(credentials::AZURE, target)),
                };
                Ok(azure::Client::connect(credential)?)
            })
            .cloned()
    }

    pub fn cloudflare(&self, target: impl fmt::Display) -> Result<cloudflare::Client, AccountError> {
        self.clients.cloudflare.get_or_try_init(|| Ok(cloudflare::Client::connect(self.token(credentials::CLOUDFLARE, target)?)?)).cloned()
    }

    pub fn digitalocean(&self, target: impl fmt::Display) -> Result<digitalocean::Client, AccountError> {
        self.clients.digitalocean.get_or_try_init(|| Ok(digitalocean::Client::connect(self.token(credentials::DIGITALOCEAN, target)?)?)).cloned()
    }

    pub fn google(&self, target: impl fmt::Display) -> Result<google::Client, AccountError> {
        self.clients
            .google
            .get_or_try_init(|| {
                let credential = match (self.value(credentials::GOOGLE_SERVICE_ACCOUNT), self.value(credentials::GOOGLE_EXTERNAL_ACCOUNT)) {
                    (Some(json), _) => google::Credential::ServiceAccount(json),
                    (None, Some(json)) => google::Credential::ExternalAccount(json),
                    (None, None) if self.is_native() => google::Credential::ApplicationDefault,
                    (None, None) => return Err(self.missing(credentials::GOOGLE, target)),
                };
                Ok(google::Client::connect(credential)?)
            })
            .cloned()
    }

    pub fn hostinger(&self, target: impl fmt::Display) -> Result<hostinger::Client, AccountError> {
        self.clients.hostinger.get_or_try_init(|| Ok(hostinger::Client::connect(self.token(credentials::HOSTINGER, target)?)?)).cloned()
    }

    pub fn incus(&self, spec: &provider::incus::Machine) -> Result<incus::Client, AccountError> {
        let slot = Arc::clone(self.clients.incus.lock().unwrap_or_else(PoisonError::into_inner).entry((spec.endpoint.clone(), spec.project.clone())).or_default());
        slot.get_or_try_init(|| match &spec.endpoint {
            Endpoint::Unix(socket) => Ok(incus::Client::unix(socket, &spec.project)?),
            Endpoint::Https(url) => {
                let identity = self.token(credentials::INCUS, url)?;
                let authority = self.value(credentials::INCUS_SERVER_CA).map(str::as_bytes);
                Ok(incus::Client::https(url.clone(), identity.as_bytes(), authority, &spec.project)?)
            }
        })
        .cloned()
    }

    fn value(&self, name: &str) -> Option<&str> { self.names.get(credential_variable(self.prefix(), name).as_ref()).map(SecretString::expose_secret).filter(|value| !value.is_empty()) }

    fn missing(&self, sets: CredentialSets, target: impl fmt::Display) -> AccountError {
        AccountError::MissingCredential { target: target.to_string(), credential: Secret::credential(self.prefix(), sets) }
    }

    const fn is_native(&self) -> bool { self.native && self.prefix.is_none() }
}
