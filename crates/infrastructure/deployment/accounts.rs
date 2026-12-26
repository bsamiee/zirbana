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

use self::credentials::{
    AWS, AWS_KEY, AZURE, AZURE_AUDIENCE, AZURE_GITHUB, AZURE_SECRET, AZURE_TOKEN, CLOUDFLARE, CredentialSets, DIGITALOCEAN, GOOGLE, GOOGLE_KEY, HOSTINGER, INCUS, Secret, credential_variable,
};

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
            Self::Source(error) => error.status(),
            Self::Dns(source) => source.status(),
            Self::Provider(source) => source.status(),
            Self::MissingCredential { .. } | Self::Unissued { .. } | Self::Unusable { .. } | Self::Unavailable { .. } => None,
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
    incus: Mutex<BTreeMap<(Endpoint, String), Arc<OnceLock<incus::Client>>>>,
    tailscale: OnceLock<tailscale::Client>,
}

impl Accounts {
    pub(crate) fn scope(&self, prefix: Option<&VariableName>) -> Self { Self { prefix: prefix.cloned(), ..self.clone() } }

    fn clients(&self) -> Arc<Clients> { Arc::clone(self.clients.lock().entry(self.prefix.clone()).or_default()) }

    // --- [CREDENTIALS]

    fn login<'held, T>(&'held self, sets: CredentialSets, target: impl fmt::Display, read: impl FnOnce(&[&str], &[&'held str]) -> Option<T>) -> Result<T, AccountError> {
        let complete = sets.first_complete(|name| self.value(name), self.is_native());
        complete
            .and_then(|(names, values)| read(names, &values))
            .ok_or_else(|| AccountError::MissingCredential { target: target.to_string(), credential: Secret::credential(self.prefix.as_ref(), sets) })
    }

    fn keys<const N: usize>(&self, sets: CredentialSets, target: impl fmt::Display) -> Result<[&str; N], AccountError> { self.login(sets, target, |_, values| values.as_array().copied()) }

    fn access_key(&self, sets: CredentialSets, target: impl fmt::Display) -> Result<AccessKey<'_>, AccountError> {
        self.keys(sets, target).map(|[id, secret]| AccessKey { id, secret, session_token: self.beside(sets) })
    }

    fn beside(&self, sets: CredentialSets) -> Option<&str> { self.value(sets.beside?) }

    fn value(&self, name: &str) -> Option<&str> { self.credentials.names.get(credential_variable(self.prefix.as_ref(), name).as_ref()).map(SecretString::expose_secret) }

    const fn is_native(&self) -> bool { self.credentials.is_ambient() && self.prefix.is_none() }

    // --- [CLIENTS]

    fn client<Client: Clone>(
        &self,
        slot: &OnceLock<Client>,
        sets: CredentialSets,
        target: impl fmt::Display,
        connect: impl FnOnce(&[&str], &[&str]) -> Option<Result<Client, ProviderError>>,
    ) -> Result<Client, AccountError> {
        let unusable = |source: ProviderError| AccountError::Unusable { target: format!("{target}, which reads {},", Secret::credential(self.prefix.as_ref(), sets)), source: source.into() };
        slot.get_or_try_init(|| self.login(sets, &target, connect)?.map_err(unusable)).cloned()
    }

    async fn aws(&self, region: Option<&str>, target: impl fmt::Display) -> Result<SdkConfig, AccountError> {
        let slot = Arc::clone(self.clients().aws.lock().entry(region.map(str::to_owned)).or_default());
        slot.get_or_try_init(async || {
            let credential = self.login(AWS, target, |names, values| match (names, values) {
                ([], _) => Some(aws::Credential::Environment),
                (AWS_KEY, &[id, secret]) => Some(aws::Credential::Key(AccessKey { id, secret, session_token: self.beside(AWS) })),
                (_, &[role, token_file]) => Some(aws::Credential::WebIdentity { role, token_file: Path::new(token_file) }),
                _ => None,
            })?;
            Ok(Box::pin(aws::connect(credential, region)).await)
        })
        .await
        .cloned()
    }

    fn azure(&self, target: impl fmt::Display) -> Result<azure::Client, AccountError> {
        let authority = self.beside(AZURE).or_else(|| (!self.is_native()).then_some(""));
        self.client(&self.clients().azure, AZURE, target, |names, values| {
            let credential = match (names, values) {
                ([], _) => azure::Credential::Environment,
                (AZURE_TOKEN, &[token]) => azure::Credential::AccessToken(token),
                (_, &[client]) => azure::Credential::ManagedIdentity { client: Some(client) },
                (AZURE_SECRET, &[tenant, client, secret]) => azure::Credential::ClientSecret { tenant, client, secret },
                (AZURE_GITHUB, &[tenant, client]) => {
                    let audience = self.value(AZURE_AUDIENCE);
                    return Some(
                        zirbana_accounts::github::Identity::actions()
                            .and_then(|identity| azure::Client::connect(azure::Credential::GitHub { tenant, client, audience, identity: &identity }, authority)),
                    );
                }
                (_, &[tenant, client, token_file]) => azure::Credential::WorkloadIdentity { tenant, client, token_file: Path::new(token_file) },
                _ => return None,
            };
            Some(azure::Client::connect(credential, authority))
        })
    }

    pub(crate) fn cloudflare(&self, target: impl fmt::Display) -> Result<cloudflare::Client, AccountError> {
        self.client(&self.clients().cloudflare, CLOUDFLARE, target, |_, values| values.as_array().map(|&[token]| cloudflare::Client::connect(token)))
    }

    fn digitalocean(&self, target: impl fmt::Display) -> Result<digitalocean::Client, AccountError> {
        self.client(&self.clients().digitalocean, DIGITALOCEAN, target, |_, values| values.as_array().map(|&[token]| digitalocean::Client::connect(token)))
    }

    fn google(&self, target: impl fmt::Display) -> Result<google::Client, AccountError> {
        self.client(&self.clients().google, GOOGLE, target, |names, values| match (names, values) {
            ([], _) => Some(google::Client::connect(google::Credential::ApplicationDefault)),
            (GOOGLE_KEY, &[key]) => Some(google::Client::connect(google::Credential::ServiceAccount(key))),
            (_, &[source]) => Some(google::Client::connect(google::Credential::ExternalAccount(source))),
            _ => None,
        })
    }

    fn hostinger(&self, target: impl fmt::Display) -> Result<hostinger::Client, AccountError> {
        self.client(&self.clients().hostinger, HOSTINGER, target, |_, values| values.as_array().map(|&[token]| hostinger::Client::connect(token)))
    }

    fn incus(&self, spec: &provider::incus::Machine) -> Result<incus::Client, AccountError> {
        let slot = Arc::clone(self.clients().incus.lock().entry((spec.endpoint.clone(), spec.project.to_string())).or_default());
        match &spec.endpoint {
            Endpoint::Unix(socket) => Ok(slot.get_or_try_init(|| incus::Client::unix(socket, &spec.project))?.clone()),
            Endpoint::Https(url) => self.client(&slot, INCUS, url, |_, values| {
                values.as_array().map(|&[identity]| incus::Client::https(url.as_ref().clone(), identity.as_bytes(), self.beside(INCUS).map(str::as_bytes), &spec.project))
            }),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use compute::{AssetDetails, Offering};
pub use costs::{BilledAccount, BillingScope};
pub use secrets::Secrets;
