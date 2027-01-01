use core::{fmt, iter};
use std::io;
use std::sync::Arc;

use itertools::Itertools;
use tokio::sync::OnceCell;
use zirbana::{names::VariableName, provider::incus::Endpoint, secrets::Source};
use zirbana_accounts::{Cache, ProviderError, Status, aws, incus};
use zirbana_dns::DnsError;
use zirbana_state::StateFailure;

use self::credentials::{Aws, Incus, Login, Secret, Variables};
use crate::host::{Host, Run};
use crate::{Classified, DeploymentError, FailureClass};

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
    pub fn status(&self) -> Option<Status> {
        match self {
            Self::Source(error) => error.status(),
            Self::Dns(source) => source.status(),
            Self::Provider(source) => Some(source.status()),
            Self::Unissued { source, .. } | Self::Unusable { source, .. } => source.downcast_ref().map(ProviderError::status),
            Self::MissingCredential { .. } | Self::Unavailable { .. } => None,
        }
    }
}

impl Classified for AccountError {
    fn class(&self) -> FailureClass {
        match self {
            Self::Source(source) => source.class(),
            Self::MissingCredential { .. } => FailureClass::Forbidden,
            Self::Unissued { .. } => self.status().unwrap_or_default().kind().into(),
            Self::Unusable { source, .. } => match self.status().filter(|status| !status.is_open()) {
                None => source.downcast_ref::<StateFailure>().map(Classified::class).or_else(|| source.downcast_ref::<io::Error>().map(Classified::class)).unwrap_or(FailureClass::Refused),
                Some(status) => status.kind().into(),
            },
            Self::Unavailable { .. } => FailureClass::Refused,
            Self::Provider(source) => source.class(),
            Self::Dns(source) => source.class(),
        }
    }

    fn raised(self) -> DeploymentError {
        match self {
            Self::Provider(source) => source.into(),
            Self::Dns(source) => source.into(),
            error @ (Self::Source(_) | Self::MissingCredential { .. } | Self::Unissued { .. } | Self::Unusable { .. } | Self::Unavailable { .. }) => Arc::new(error).into(),
        }
    }
}

#[derive(Debug, Default)]
struct Supply {
    origin: Option<(Source, Cache, Host)>,
    secrets: OnceCell<Secrets>,
}

#[derive(Debug, Clone, Default)]
pub struct Accounts {
    supply: Arc<Supply>,
    prefix: Option<VariableName>,
    clients: Cache,
}

impl Accounts {
    pub(crate) fn read(source: &Source, run: &Run, host: &Host) -> Self { Self::over(Supply { origin: Some((source.clone(), run.reads.clone(), host.clone())), secrets: OnceCell::new() }) }

    fn over(supply: Supply) -> Self { Self { supply: Arc::new(supply), prefix: None, clients: Cache::default() } }

    pub(crate) async fn credentials(&self) -> Result<&Secrets, AccountError> {
        let Supply { origin, secrets } = &*self.supply;
        let reading = async || match origin {
            Some((source, reads, host)) => Secrets::read(source, reads, host).await,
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

    async fn incus(&self, endpoint: &Endpoint, project: &str) -> Result<incus::Project, AccountError> {
        match endpoint {
            Endpoint::Unix(socket) => Ok(self.clients.get(&format!("{}/{project}", socket.display()), async || incus::Project::unix(socket, project)).await?),
            Endpoint::Https(url) => {
                let connect = async || {
                    let (identity, authority) = self.login(Incus, url).await?;
                    incus::Project::https(url.as_ref().clone(), identity.as_bytes(), authority.map(str::as_bytes), project).map_err(self.unusable::<Incus>(url))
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
