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

use self::credentials::{CredentialSets, Secret, credential_variable};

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

    pub(crate) const fn prefix(&self) -> Option<&VariableName> { self.prefix.as_ref() }

    // --- [CREDENTIALS]

    pub(crate) fn keys<const N: usize>(&self, sets: CredentialSets, target: impl fmt::Display) -> Result<[&str; N], AccountError> { self.held(sets).ok_or_else(|| self.missing(sets, target)) }

    pub(crate) fn token(&self, sets: CredentialSets, target: impl fmt::Display) -> Result<&str, AccountError> { self.keys(sets, target).map(|[token]| token) }

    fn held<const N: usize>(&self, sets: CredentialSets) -> Option<[&str; N]> { sets.iter().filter_map(<[_]>::as_array).find_map(|names| self.values(*names)) }

    fn values<const N: usize>(&self, names: [&str; N]) -> Option<[&str; N]> { names.try_map(|name| self.value(name)) }

    fn value(&self, name: &str) -> Option<&str> { self.names.get(credential_variable(self.prefix(), name).as_ref()).map(SecretString::expose_secret).filter(|value| !value.is_empty()) }

    fn ambient<Login>(&self, sets: CredentialSets, login: Login) -> Option<Login> { (self.is_native() && !sets.iter().flatten().any(|name| self.value(name).is_some())).then_some(login) }

    const fn is_native(&self) -> bool { self.native && self.prefix.is_none() }

    fn missing(&self, sets: CredentialSets, target: impl fmt::Display) -> AccountError {
        AccountError::MissingCredential { target: target.to_string(), credential: Secret::credential(self.prefix(), sets) }
    }

    // --- [CLIENTS]

    fn client<Credential, Client: Clone>(
        &self,
        slot: &OnceLock<Client>,
        sets: CredentialSets,
        target: impl fmt::Display,
        credential: Option<Credential>,
        connect: impl FnOnce(Credential) -> Result<Client, ProviderError>,
    ) -> Result<Client, AccountError> {
        let opened = slot.get_or_try_init(|| {
            let credential = credential.ok_or_else(|| self.missing(sets, &target))?;
            connect(credential).map_err(|source| AccountError::Unusable { target: format!("{target}, which reads {},", Secret::credential(self.prefix(), sets)), source: source.into() })
        });
        opened.cloned()
    }

    pub(crate) async fn aws(&self, region: &str, target: impl fmt::Display) -> Result<SdkConfig, AccountError> { self.aws_in(Some(region), target).await }

    async fn aws_in(&self, region: Option<&str>, target: impl fmt::Display) -> Result<SdkConfig, AccountError> {
        let slot = Arc::clone(self.clients.aws.lock().entry(region.map(str::to_owned)).or_default());
        slot.get_or_try_init(async || {
            let key = self.values([credentials::AWS_ACCESS_KEY_ID, credentials::AWS_SECRET_ACCESS_KEY]);
            let role = self.values([credentials::AWS_ROLE_ARN, credentials::AWS_WEB_IDENTITY_TOKEN_FILE]);
            let credential = key
                .map(|[id, secret]| aws::Credential::Key(AccessKey { id, secret, session_token: self.value(credentials::AWS_SESSION_TOKEN) }))
                .or_else(|| role.map(|[role, token_file]| aws::Credential::WebIdentity { role, token_file: Path::new(token_file) }))
                .or_else(|| self.ambient(credentials::AWS, aws::Credential::Environment))
                .ok_or_else(|| self.missing(credentials::AWS, target))?;
            Ok(Box::pin(aws::connect(credential, region)).await)
        })
        .await
        .cloned()
    }

    pub(crate) fn azure(&self, target: impl fmt::Display) -> Result<azure::Client, AccountError> {
        let secret = self.values([credentials::AZURE_TENANT_ID, credentials::AZURE_CLIENT_ID, credentials::AZURE_CLIENT_SECRET]);
        let workload = self.values([credentials::AZURE_TENANT_ID, credentials::AZURE_CLIENT_ID, credentials::AZURE_FEDERATED_TOKEN_FILE]);
        let credential = self
            .value(credentials::AZURE_ACCESS_TOKEN)
            .map(azure::Credential::AccessToken)
            .or_else(|| secret.map(|[tenant, client, secret]| azure::Credential::ClientSecret { tenant, client, secret }))
            .or_else(|| workload.map(|[tenant, client, token_file]| azure::Credential::WorkloadIdentity { tenant, client, token_file: Path::new(token_file) }))
            .or_else(|| self.value(credentials::AZURE_CLIENT_ID).map(|client| azure::Credential::ManagedIdentity { client }))
            .or_else(|| self.ambient(credentials::AZURE, azure::Credential::Environment));
        let authority = self.value(credentials::AZURE_AUTHORITY_HOST).or_else(|| (!self.is_native()).then_some(""));
        self.client(&self.clients.azure, credentials::AZURE, target, credential, |credential| azure::Client::connect(credential, authority))
    }

    pub(crate) fn cloudflare(&self, target: impl fmt::Display) -> Result<cloudflare::Client, AccountError> {
        self.client(&self.clients.cloudflare, credentials::CLOUDFLARE, target, self.held(credentials::CLOUDFLARE), |[token]| cloudflare::Client::connect(token))
    }

    pub(crate) fn digitalocean(&self, target: impl fmt::Display) -> Result<digitalocean::Client, AccountError> {
        self.client(&self.clients.digitalocean, credentials::DIGITALOCEAN, target, self.held(credentials::DIGITALOCEAN), |[token]| digitalocean::Client::connect(token))
    }

    pub(crate) fn google(&self, target: impl fmt::Display) -> Result<google::Client, AccountError> {
        let credential = self
            .value(credentials::GOOGLE_SERVICE_ACCOUNT)
            .map(google::Credential::ServiceAccount)
            .or_else(|| self.value(credentials::GOOGLE_EXTERNAL_ACCOUNT).map(google::Credential::ExternalAccount))
            .or_else(|| self.ambient(credentials::GOOGLE, google::Credential::ApplicationDefault));
        self.client(&self.clients.google, credentials::GOOGLE, target, credential, google::Client::connect)
    }

    pub(crate) fn hostinger(&self, target: impl fmt::Display) -> Result<hostinger::Client, AccountError> {
        self.client(&self.clients.hostinger, credentials::HOSTINGER, target, self.held(credentials::HOSTINGER), |[token]| hostinger::Client::connect(token))
    }

    pub(crate) fn incus(&self, spec: &provider::incus::Machine) -> Result<incus::Client, AccountError> {
        let slot = Arc::clone(self.clients.incus.lock().entry((spec.endpoint.clone(), spec.project.to_string())).or_default());
        match &spec.endpoint {
            Endpoint::Unix(socket) => Ok(slot.get_or_try_init(|| incus::Client::unix(socket, spec.project.as_ref()))?.clone()),
            Endpoint::Https(url) => self.client(&slot, credentials::INCUS, url, self.held(credentials::INCUS), |[identity]| {
                incus::Client::https(url.as_ref().clone(), identity.as_bytes(), self.value(credentials::INCUS_SERVER_CA).map(str::as_bytes), spec.project.as_ref())
            }),
        }
    }
}
