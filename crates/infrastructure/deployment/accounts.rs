use core::fmt;
use std::sync::{Arc, OnceLock};
use std::{collections::BTreeMap, path::Path, sync::nonpoison::Mutex};

use aws_types::SdkConfig;
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::OnceCell;
use zirbana::{names::VariableName, provider, provider::incus::Endpoint};
use zirbana_accounts::{ProviderError, aws, aws_sdk::AccessKey, azure, cloudflare, digitalocean, google, hostinger, incus};
use zirbana_dns::DnsError;
use zirbana_mesh_networks::tailscale;

use self::credentials::{AWS, AZURE, AZURE_AUDIENCE, CLOUDFLARE, CredentialSets, DIGITALOCEAN, GOOGLE, HOSTINGER, INCUS, Login, Secret, credential_variable};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod compute;
mod costs;
pub mod credentials;
pub(crate) mod object_storage;
pub(crate) mod providers;
pub mod requirements;
mod secrets;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AccountError {
    #[error(transparent)]
    Source(Arc<Self>),
    #[error("{target} needs {credential}, which is not set")]
    MissingCredential { target: String, credential: Secret },
    #[error("{target} could not obtain access with {credential}")]
    Unissued { target: String, credential: Secret, source: Box<dyn core::error::Error + Send + Sync> },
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
            Self::Source(error) => error.status(),
            Self::Dns(source) => source.status(),
            Self::Provider(source) => source.status(),
            Self::Unissued { source, .. } | Self::Unusable { source, .. } => source.downcast_ref::<ProviderError>().and_then(ProviderError::status),
            Self::MissingCredential { .. } | Self::Unavailable { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Accounts {
    pub(crate) credentials: Secrets,
    prefix: Option<VariableName>,
    clients: Arc<Mutex<BTreeMap<Option<VariableName>, Arc<Clients>>>>,
}

#[derive(Debug, Default)]
struct Clients {
    aws: Mutex<BTreeMap<Option<String>, Arc<OnceCell<SdkConfig>>>>,
    azure: OnceLock<azure::Client>,
    cloudflare: OnceLock<cloudflare::Client>,
    digitalocean: OnceLock<digitalocean::Client>,
    google: OnceLock<google::Client>,
    hostinger: OnceLock<hostinger::Client>,
    incus: Mutex<BTreeMap<(Endpoint, provider::ProviderName), Arc<OnceLock<incus::Client>>>>,
    tailscale: OnceLock<tailscale::Client>,
}

impl Accounts {
    pub(crate) fn scope(&self, prefix: Option<&VariableName>) -> Self { Self { credentials: self.credentials.clone(), prefix: prefix.cloned(), clients: Arc::clone(&self.clients) } }

    fn clients(&self) -> Arc<Clients> { Arc::clone(self.clients.lock().entry(self.prefix.clone()).or_default()) }

    // --- [CREDENTIALS]

    fn login<'held, T>(&'held self, sets: CredentialSets, target: impl fmt::Display, read: impl FnOnce(Login<&'held str>) -> Option<T>) -> Result<T, AccountError> {
        let complete = sets.first_complete(self.prefix.as_ref(), |name| self.credentials.names.get(name).map(SecretString::expose_secret), self.credentials.is_ambient());
        complete.and_then(read).ok_or_else(|| AccountError::MissingCredential { target: target.to_string(), credential: Secret::credential(self.prefix.as_ref(), sets) })
    }

    fn access_key(&self, sets: CredentialSets, target: impl fmt::Display) -> Result<AccessKey<'_>, AccountError> {
        self.login(sets, target, |login| {
            let Login::AccessKey([id, secret]) = login else { return None };
            Some(AccessKey { id, secret, session_token: self.beside(sets) })
        })
    }

    fn beside(&self, sets: CredentialSets) -> Option<&str> { self.value(sets.beside?) }

    fn value(&self, name: &str) -> Option<&str> { self.credentials.names.get(credential_variable(self.prefix.as_ref(), name).as_ref()).map(SecretString::expose_secret) }

    // --- [CLIENTS]

    fn client<Client: Clone>(
        &self,
        slot: &OnceLock<Client>,
        sets: CredentialSets,
        target: impl fmt::Display,
        connect: impl FnOnce(Login<&str>) -> Option<Result<Client, ProviderError>>,
    ) -> Result<Client, AccountError> {
        let unusable = |source: ProviderError| AccountError::Unusable { target: format!("{target}, which reads {},", Secret::credential(self.prefix.as_ref(), sets)), source: source.into() };
        slot.get_or_try_init(|| self.login(sets, &target, connect)?.map_err(unusable)).cloned()
    }

    async fn aws(&self, region: Option<&str>, target: impl fmt::Display) -> Result<SdkConfig, AccountError> {
        let slot = Arc::clone(self.clients().aws.lock().entry(region.map(str::to_owned)).or_default());
        slot.get_or_try_init(async || {
            let credential = self.login(AWS, target, |login| match login {
                Login::Ambient => Some(aws::Credential::Environment),
                Login::AccessKey([id, secret]) => Some(aws::Credential::Key(AccessKey { id, secret, session_token: self.beside(AWS) })),
                Login::WebIdentity([role, token_file]) => Some(aws::Credential::WebIdentity { role, token_file: Path::new(token_file) }),
                _ => None,
            })?;
            Ok(Box::pin(aws::connect(credential, region)).await)
        })
        .await
        .cloned()
    }

    fn azure(&self, target: impl fmt::Display) -> Result<azure::Client, AccountError> {
        self.client(&self.clients().azure, AZURE, target, |login| {
            let authority = self.beside(AZURE);
            let credential = match login {
                Login::Ambient => azure::Credential::Environment,
                Login::Secret([token]) => azure::Credential::AccessToken(token),
                Login::ManagedIdentity([client]) => azure::Credential::ManagedIdentity { client: Some(client) },
                Login::ClientSecret([tenant, client, secret]) => azure::Credential::ClientSecret { tenant, client, secret },
                Login::GitHub([tenant, client]) => {
                    let audience = self.value(AZURE_AUDIENCE);
                    return Some(
                        zirbana_accounts::github::Identity::actions()
                            .and_then(|identity| azure::Client::connect(azure::Credential::GitHub { tenant, client, audience, identity: &identity }, authority)),
                    );
                }
                Login::WorkloadIdentity([tenant, client, token_file]) => azure::Credential::WorkloadIdentity { tenant, client, token_file: Path::new(token_file) },
                _ => return None,
            };
            Some(azure::Client::connect(credential, authority))
        })
    }

    pub(crate) fn cloudflare(&self, target: impl fmt::Display) -> Result<cloudflare::Client, AccountError> {
        self.client(&self.clients().cloudflare, CLOUDFLARE, target, |login| login.secret().map(cloudflare::Client::connect))
    }

    fn digitalocean(&self, target: impl fmt::Display) -> Result<digitalocean::Client, AccountError> {
        self.client(&self.clients().digitalocean, DIGITALOCEAN, target, |login| login.secret().map(digitalocean::Client::connect))
    }

    fn google(&self, target: impl fmt::Display) -> Result<google::Client, AccountError> {
        self.client(&self.clients().google, GOOGLE, target, |login| match login {
            Login::Ambient => Some(google::Client::connect(google::Credential::ApplicationDefault)),
            Login::ServiceAccount([key]) => Some(google::Client::connect(google::Credential::ServiceAccount(key))),
            Login::ExternalAccount([source]) => Some(google::Client::connect(google::Credential::ExternalAccount(source))),
            _ => None,
        })
    }

    fn hostinger(&self, target: impl fmt::Display) -> Result<hostinger::Client, AccountError> {
        self.client(&self.clients().hostinger, HOSTINGER, target, |login| login.secret().map(hostinger::Client::connect))
    }

    fn incus(&self, spec: &provider::incus::Machine) -> Result<incus::Client, AccountError> {
        let slot = Arc::clone(self.clients().incus.lock().entry((spec.endpoint.clone(), spec.project.clone())).or_default());
        match &spec.endpoint {
            Endpoint::Unix(socket) => Ok(slot.get_or_try_init(|| incus::Client::unix(socket, &spec.project))?.clone()),
            Endpoint::Https(url) => self.client(&slot, INCUS, url, |login| {
                login.secret().map(|identity| incus::Client::https(url.as_ref().clone(), identity.as_bytes(), self.beside(INCUS).map(str::as_bytes), &spec.project))
            }),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use compute::{AssetDetails, Offering};
pub use costs::{BilledAccount, BillingScope};
pub use secrets::Secrets;
