use core::{fmt, iter};
use std::sync::Arc;

use itertools::Itertools;
use tokio::sync::OnceCell;
use zirbana::{names::VariableName, provider::incus::Endpoint, secrets::Source};
use zirbana_accounts::{Cache, ProviderError, aws, incus};

use self::credentials::{Aws, Incus, Login, Secret, Variables};
use crate::host::{Host, Run};
use crate::{Classified, DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod compute;
mod costs;
pub mod credentials;
pub(crate) mod object_storage;
pub(crate) mod providers;
mod secrets;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("{0} is not set")]
pub struct MissingCredential(pub Secret);

impl Classified for MissingCredential {
    fn class(&self) -> FailureClass { FailureClass::Forbidden }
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

    pub(crate) async fn credentials(&self) -> Result<&Secrets, DeploymentError> {
        let Supply { origin, secrets } = &*self.supply;
        let reading = async || match origin {
            Some((source, reads, host)) => Secrets::read(source, reads, host).await,
            None => Ok(Secrets::default()),
        };
        secrets.get_or_try_init(reading).await
    }

    pub(crate) fn scope(&self, prefix: Option<&VariableName>) -> Self { Self { prefix: prefix.cloned(), ..self.clone() } }

    // --- [LOGINS]

    async fn login<L: Login>(&self, _: L) -> Result<L::Access<'_>, DeploymentError> {
        let opened = L::open(Variables::new(self.credentials().await?, self.prefix.as_ref()));
        let missing = || MissingCredential(Secret::credential(self.prefix.as_ref(), L::SETS));
        opened.ok_or_else(missing)?.map_err(self.unusable::<L>())
    }

    fn unusable<L: Login>(&self) -> impl FnOnce(ProviderError) -> DeploymentError {
        move |source| {
            let class = Some(source.status()).filter(|status| !status.is_open()).map_or(FailureClass::Refused, |status| status.kind().into());
            DeploymentError::reported(class, source).during(format!("sign in with {}", Secret::credential(self.prefix.as_ref(), L::SETS)))
        }
    }

    // --- [CLIENTS]

    async fn client<L, Client>(&self, login: L) -> Result<Client, DeploymentError>
    where
        L: for<'source> Login<Access<'source> = Client>,
        Client: Clone + Send + Sync + 'static,
    {
        self.clients.get(&self.key([]), async || self.login(login).await).await
    }

    async fn aws(&self, region: Option<&str>) -> Result<aws::Account, DeploymentError> {
        let connect = async || Ok(Box::pin(aws::Account::connect(self.login(Aws).await?, region)).await);
        self.clients.get(&self.key(region), connect).await
    }

    async fn incus(&self, endpoint: &Endpoint, project: &str) -> Result<incus::Project, DeploymentError> {
        match endpoint {
            Endpoint::Unix(socket) => Ok(self.clients.get(&format!("{}/{project}", socket.display()), async || incus::Project::unix(socket, project)).await?),
            Endpoint::Https(url) => {
                let connect = async || {
                    let (identity, authority) = self.login(Incus).await?;
                    incus::Project::https(url.as_ref().clone(), identity.as_bytes(), authority.map(str::as_bytes), project).map_err(self.unusable::<Incus>())
                };
                self.clients.get(&self.key([url.as_ref().as_str(), project]), connect).await
            }
        }
    }

    fn key<'part>(&'part self, parts: impl IntoIterator<Item = &'part str>) -> String { iter::once(self.prefix.as_ref().map_or("", AsRef::as_ref)).chain(parts).join("/") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn lacking(target: impl fmt::Display, missing: &str) -> DeploymentError { DeploymentError::reported(FailureClass::Refused, format!("{target} has no {missing}")) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use compute::AssetDetails;
pub use costs::{BilledAccount, BillingScope};
pub use secrets::Secrets;
