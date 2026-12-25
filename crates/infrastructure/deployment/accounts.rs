use core::fmt;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, OnceLock};

use aws_types::SdkConfig;
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::OnceCell;
use zirbana::names::VariableName;
use zirbana::provider;
use zirbana::provider::incus::Endpoint;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::{ProviderError, aws, azure, cloudflare, digitalocean, google, hostinger, incus};
use zirbana_dns::DnsError;
use zirbana_mesh_networks::tailscale;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod compute;
mod costs;
pub mod credentials;
pub(crate) mod object_storage;
pub(crate) mod providers;
pub mod requirements;

pub use compute::{AssetDetails, Offering};
pub use costs::{BilledAccount, BillingScope};
pub use requirements::Secrets;

use self::credentials::{AWS, AZURE, CLOUDFLARE, CredentialSets, DIGITALOCEAN, GOOGLE, HOSTINGER, INCUS, Secret, credential_variable};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AccountError {
    #[error("{target} needs {credential}, which is not set")]
    MissingCredential { target: String, credential: Secret },
    #[error("{target} needs a usable {credential}, or a login on this computer. The one found gave no access: {reason}")]
    Unissued { target: String, credential: Secret, reason: String },
    #[error("{target} cannot be opened")]
    Unusable { target: String, source: Box<dyn core::error::Error + Send + Sync> },
    #[error("{target} has no {missing}")]
    Unavailable { target: String, missing: &'static str },
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error(transparent)]
    Dns(#[from] DnsError),
}

impl AccountError {
    #[must_use]
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Dns(source) => source.status(),
            Self::Provider(source) => source.status(),
            Self::MissingCredential { .. } | Self::Unissued { .. } | Self::Unusable { .. } | Self::Unavailable { .. } => None,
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
        Self { names: Arc::new(names.clone()), native, prefix: None, clients: Arc::default(), scopes: Arc::default() }.scope(None)
    }

    pub(crate) fn scope(&self, prefix: Option<&VariableName>) -> Self {
        let clients = Arc::clone(self.scopes.lock().entry(prefix.cloned()).or_default());
        Self { prefix: prefix.cloned(), clients, ..self.clone() }
    }

    // --- [CREDENTIALS]

    fn login<'held, T>(&'held self, sets: CredentialSets, target: impl fmt::Display, read: impl FnOnce(&[(&'static str, &'held str)]) -> Option<T>) -> Result<T, AccountError> {
        let row = sets.first_complete(|name| self.value(name), self.is_native());
        row.and_then(|row| read(&row)).ok_or_else(|| AccountError::MissingCredential { target: target.to_string(), credential: Secret::credential(self.prefix.as_ref(), sets) })
    }

    fn keys<const N: usize>(&self, sets: CredentialSets, target: impl fmt::Display) -> Result<[&str; N], AccountError> { self.login(sets, target, values) }

    fn access_key(&self, sets: CredentialSets, target: impl fmt::Display) -> Result<AccessKey<'_>, AccountError> {
        self.keys(sets, target).map(|[id, secret]| AccessKey { id, secret, session_token: self.beside(sets) })
    }

    fn beside(&self, sets: CredentialSets) -> Option<&str> { self.value(sets.beside?) }

    fn value(&self, name: &str) -> Option<&str> { self.names.get(credential_variable(self.prefix.as_ref(), name).as_ref()).map(SecretString::expose_secret).filter(|value| !value.is_empty()) }

    const fn is_native(&self) -> bool { self.native && self.prefix.is_none() }

    // --- [CLIENTS]

    fn client<Client: Clone>(
        &self,
        slot: &OnceLock<Client>,
        sets: CredentialSets,
        target: impl fmt::Display,
        connect: impl FnOnce(&[(&'static str, &str)]) -> Option<Result<Client, ProviderError>>,
    ) -> Result<Client, AccountError> {
        let unusable = |source: ProviderError| AccountError::Unusable { target: format!("{target}, which reads {},", Secret::credential(self.prefix.as_ref(), sets)), source: source.into() };
        slot.get_or_try_init(|| self.login(sets, &target, connect)?.map_err(unusable)).cloned()
    }

    async fn aws(&self, region: Option<&str>, target: impl fmt::Display) -> Result<SdkConfig, AccountError> {
        let slot = Arc::clone(self.clients.aws.lock().entry(region.map(str::to_owned)).or_default());
        slot.get_or_try_init(async || {
            let credential = self.login(AWS, target, |row| match *row {
                [] => Some(aws::Credential::Environment),
                [(_, id), ("AWS_SECRET_ACCESS_KEY", secret)] => Some(aws::Credential::Key(AccessKey { id, secret, session_token: self.beside(AWS) })),
                [(_, role), (_, token_file)] => Some(aws::Credential::WebIdentity { role, token_file: Path::new(token_file) }),
                _ => None,
            })?;
            Ok(Box::pin(aws::connect(credential, region)).await)
        })
        .await
        .cloned()
    }

    fn azure(&self, target: impl fmt::Display) -> Result<azure::Client, AccountError> {
        let authority = self.beside(AZURE).or_else(|| (!self.is_native()).then_some(""));
        self.client(&self.clients.azure, AZURE, target, |row| {
            let credential = match *row {
                [] => azure::Credential::Environment,
                [("AZURE_ACCESS_TOKEN", token)] => azure::Credential::AccessToken(token),
                [(_, client)] => azure::Credential::ManagedIdentity { client: Some(client) },
                [(_, tenant), (_, client), ("AZURE_CLIENT_SECRET", secret)] => azure::Credential::ClientSecret { tenant, client, secret },
                [(_, tenant), (_, client), (_, token_file)] => azure::Credential::WorkloadIdentity { tenant, client, token_file: Path::new(token_file) },
                _ => return None,
            };
            Some(azure::Client::connect(credential, authority))
        })
    }

    pub(crate) fn cloudflare(&self, target: impl fmt::Display) -> Result<cloudflare::Client, AccountError> {
        self.client(&self.clients.cloudflare, CLOUDFLARE, target, |row| values(row).map(|[token]| cloudflare::Client::connect(token)))
    }

    fn digitalocean(&self, target: impl fmt::Display) -> Result<digitalocean::Client, AccountError> {
        self.client(&self.clients.digitalocean, DIGITALOCEAN, target, |row| values(row).map(|[token]| digitalocean::Client::connect(token)))
    }

    fn google(&self, target: impl fmt::Display) -> Result<google::Client, AccountError> {
        self.client(&self.clients.google, GOOGLE, target, |row| match *row {
            [] => Some(google::Client::connect(google::Credential::ApplicationDefault)),
            [("GOOGLE_SERVICE_ACCOUNT_JSON", key)] => Some(google::Client::connect(google::Credential::ServiceAccount(key))),
            [(_, source)] => Some(google::Client::connect(google::Credential::ExternalAccount(source))),
            _ => None,
        })
    }

    fn hostinger(&self, target: impl fmt::Display) -> Result<hostinger::Client, AccountError> {
        self.client(&self.clients.hostinger, HOSTINGER, target, |row| values(row).map(|[token]| hostinger::Client::connect(token)))
    }

    fn incus(&self, spec: &provider::incus::Machine) -> Result<incus::Client, AccountError> {
        let slot = Arc::clone(self.clients.incus.lock().entry((spec.endpoint.clone(), spec.project.to_string())).or_default());
        match &spec.endpoint {
            Endpoint::Unix(socket) => Ok(slot.get_or_try_init(|| incus::Client::unix(socket, &spec.project))?.clone()),
            Endpoint::Https(url) => self
                .client(&slot, INCUS, url, |row| values(row).map(|[identity]| incus::Client::https(url.as_ref().clone(), identity.as_bytes(), self.beside(INCUS).map(str::as_bytes), &spec.project))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn values<'held, const N: usize>(row: &[(&'static str, &'held str)]) -> Option<[&'held str; N]> { row.as_array().map(|row| row.map(|(_, value)| value)) }
