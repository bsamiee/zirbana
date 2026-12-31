use core::{fmt, iter};
use std::io;
use std::sync::Arc;

use itertools::Itertools;
use reqwest::StatusCode;
use tokio::sync::OnceCell;
use zirbana::{names::VariableName, provider::incus::Endpoint, secrets::Source};
use zirbana_accounts::{Cache, ProviderError, aws, incus};
use zirbana_dns::DnsError;
use zirbana_state::StateFailure;

use self::credentials::{Aws, Incus, Login, Secret, Variables};
use crate::host::Host;
use crate::{DeploymentError, FailureClass};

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

impl From<&AccountError> for FailureClass {
    fn from(error: &AccountError) -> Self {
        match error {
            AccountError::Source(source) => source.as_ref().into(),
            AccountError::MissingCredential { .. } => Self::Forbidden,
            AccountError::Unissued { .. } => error.status().into(),
            AccountError::Unusable { source, .. } => match error.status() {
                None => source.downcast_ref::<StateFailure>().map(Self::from).or_else(|| source.downcast_ref::<io::Error>().map(Self::from)).unwrap_or(Self::Refused),
                status => status.into(),
            },
            AccountError::Unavailable { .. } => Self::Refused,
            AccountError::Provider(source) => source.into(),
            AccountError::Dns(source) => source.into(),
        }
    }
}

impl From<AccountError> for DeploymentError {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::Provider(source) => source.into(),
            AccountError::Dns(source) => source.into(),
            error => Self::foreign(FailureClass::from(&error), error),
        }
    }
}

#[derive(Debug, Default)]
struct Supply {
    origin: Option<(Source, Host)>,
    secrets: OnceCell<Secrets>,
}

#[derive(Debug, Clone, Default)]
pub struct Accounts {
    supply: Arc<Supply>,
    prefix: Option<VariableName>,
    clients: Cache,
}

impl From<Secrets> for Accounts {
    fn from(secrets: Secrets) -> Self { Self::over(Supply { origin: None, secrets: OnceCell::new_with(Some(secrets)) }) }
}

impl Accounts {
    fn over(supply: Supply) -> Self { Self { supply: Arc::new(supply), prefix: None, clients: Cache::default() } }

    pub(crate) fn read(source: &Source, host: &Host) -> Self { Self::over(Supply { origin: Some((source.clone(), host.clone())), secrets: OnceCell::new() }) }

    pub(crate) async fn credentials(&self) -> Result<&Secrets, AccountError> {
        let Supply { origin, secrets } = &*self.supply;
        let reading = async || match origin {
            Some((source, host)) => Secrets::read(source, host).await,
            None => Ok(Secrets::default()),
        };
        secrets.get_or_try_init(reading).await
    }

    pub(crate) fn scope(&self, prefix: Option<&VariableName>) -> Self { Self { prefix: prefix.cloned(), ..self.clone() } }

    // --- [LOGINS]

    async fn login<L: Login>(&self, _: L, target: impl fmt::Display) -> Result<L::Access<'_>, AccountError> {
        let opened = L::open(Variables::new(self.credentials().await?, self.prefix.as_ref()));
        let missing = || AccountError::MissingCredential { target: target.to_string(), credential: Secret::credential(self.prefix.as_ref(), L::SETS) };
        opened.ok_or_else(missing)?.map_err(self.unusable::<L>(&target))
    }

    fn unusable<L: Login>(&self, target: impl fmt::Display) -> impl FnOnce(ProviderError) -> AccountError {
        move |source| AccountError::Unusable { target: format!("{target}, which reads {},", Secret::credential(self.prefix.as_ref(), L::SETS)), source: source.into() }
    }

    // --- [CLIENTS]

    async fn client<L, Client>(&self, login: L, target: impl fmt::Display) -> Result<Client, AccountError>
    where
        L: for<'source> Login<Access<'source> = Client>,
        Client: Clone + Send + Sync + 'static,
    {
        self.clients.get(&self.key([]), async || self.login(login, target).await).await
    }

    async fn aws(&self, region: Option<&str>, target: impl fmt::Display) -> Result<aws::Account, AccountError> {
        let connect = async || Ok(Box::pin(aws::Account::connect(self.login(Aws, target).await?, region)).await);
        self.clients.get(&self.key(region), connect).await
    }

    async fn incus(&self, endpoint: &Endpoint, project: &str) -> Result<incus::Client, AccountError> {
        match endpoint {
            Endpoint::Unix(socket) => Ok(self.clients.get(&format!("{}/{project}", socket.display()), async || incus::Client::unix(socket, project)).await?),
            Endpoint::Https(url) => {
                let connect = async || {
                    let (identity, authority) = self.login(Incus, url).await?;
                    incus::Client::https(url.as_ref().clone(), identity.as_bytes(), authority.map(str::as_bytes), project).map_err(self.unusable::<Incus>(url))
                };
                self.clients.get(&self.key([url.as_ref().as_str(), project]), connect).await
            }
        }
    }

    fn key<'part>(&'part self, parts: impl IntoIterator<Item = &'part str>) -> String { iter::once(self.prefix.as_ref().map_or("", AsRef::as_ref)).chain(parts).join("/") }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use compute::AssetDetails;
pub use costs::{BilledAccount, BillingScope};
pub use secrets::Secrets;
