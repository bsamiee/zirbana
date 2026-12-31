use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use secrecy::SecretString;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_accounts::ObjectReference;
use zirbana_jobs::postgres::restoration::RelayProgress;
use zirbana_managed_databases::copies::{Copied, CopyOrder, Cutoff};
use zirbana_managed_databases::servers::{AdministratorSource, Endpoint, Point, Route};
use zirbana_managed_databases::{Administrator, ServerClient, Trust};
use zirbana_postgres::Hosting;
use zirbana_postgres::connection::{Connection, Tls};
use zirbana_provisioning::execution::Step;

use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::Administration;
use crate::services::postgres::{self, queues};
use crate::state::Snapshot;
use crate::state::work::Infrastructure;
use crate::state::work::servers::HostedServer;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Deref)]
pub(crate) struct HostedClient<'run> {
    pub(super) run: &'run Run,
    pub(crate) configuration: HostedServer,
    #[deref]
    pub(crate) client: ServerClient,
}

impl HostedClient<'_> {
    // --- [COPIES]

    pub(crate) async fn order_copy(&self, address: &Address, point: Point, state: &Snapshot) -> Result<CopyOrder, DeploymentError> {
        match self.service.capabilities().administrator {
            AdministratorSource::Caller => state.services.stored(self.configuration.name())?.administrator().map(drop)?,
            AdministratorSource::SecretStore | AdministratorSource::Supplier => (),
        }
        self.server.observed.endpoint(Route::Public).ok_or_else(|| refused(address, "has no public endpoint, by which this computer could sign in to a copy of it"))?;
        Ok(CopyOrder::prepare(&self.client, point).await?)
    }

    pub(crate) async fn complete_copy(
        self,
        address: &Address,
        order: &CopyOrder,
        state: &Snapshot,
        step: &Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<(Self, Administrator, Cutoff), DeploymentError> {
        self.configuration.require_version(address, &self.server)?;
        let (password, request) = (recorded_password(state, self.configuration.name()), self.reference.owner.ok_or_else(|| refused(address, "has a copy without a recorded order"))?);
        let Copied { client, administrator, cutoff } = step.bounded(order.complete(self.client, password, request, step.remaining()?)).await??;
        Ok((Self { client, ..self }, administrator, cutoff))
    }

    // --- [SESSIONS]

    pub(crate) async fn administer<T>(
        &self,
        state: &Snapshot,
        step: Option<&Step<'_, Infrastructure, DeploymentError>>,
        work: impl AsyncFnOnce(Administration<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let session = async |Administrator { endpoint: Endpoint { host, port, .. }, trust, login, database }: &Administrator| {
            let administrator = Connection { host, port: *port, tls: &tls(trust.clone()), user: &login.user, password: &login.password, database, .. };
            work(Administration { server: postgres::server(administrator, Hosting::Managed, self.run.parallel), hosted: Some(self) }).await
        };
        let administering = async || {
            OptionFuture::from(step.map(Step::admit)).await.transpose()?;
            let password = recorded_password(state, self.configuration.name());
            Ok::<_, DeploymentError>(self.client.administer(&self.run.cleanups, Route::Public, password, Duration::from_mins(5), session).await)
        };
        let (worked, withdrawn) = match step {
            Some(step) => step.bounded(administering()).await??,
            None => self.run.bounded(administering).await?,
        };
        DeploymentError::cleaned(worked, withdrawn.map_err(DeploymentError::from))
    }

    pub(crate) async fn relay_progress(&self, state: &Snapshot, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<BTreeMap<String, RelayProgress>, DeploymentError> {
        let shares = &state.services.stored(self.configuration.name())?.ownership()?.shares;
        let reading = async |server: Administration<'_>| {
            let present = server.other_databases(&BTreeSet::new()).await?;
            let copied = stream::iter(present.into_iter().filter(|database| shares.contains_key(database))).then(async |database| {
                let progress = queues::session(&server, &database, async |connection, schema| schema.relay_progress(connection, None).await).await?;
                Ok::<_, DeploymentError>(progress.map(|progress| (database, progress)))
            });
            copied.try_filter_map(async |read| Ok(read)).try_collect().await
        };
        self.administer(state, Some(step), reading).await
    }

    // --- [POOLS]

    pub(crate) async fn close_pools(&self, users: impl IntoIterator<Item: AsRef<str>>) -> Result<(), DeploymentError> {
        let failures = self.pooler(Route::Public).close(users).await;
        DeploymentError::all(failures.into_iter().map(|(pool, error)| DeploymentError::from(error).during(format!("remove pool {pool}"))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CLIENTS]

impl<'run> Operator<'run> {
    pub(crate) async fn hosted_client(&self, state: &Snapshot, runtime: &Address) -> Result<HostedClient<'run>, DeploymentError> {
        let client = self.find_hosted_client(state, runtime, state.object(runtime)).await?;
        client.ok_or_else(|| refused(runtime, "is gone at its supplier, or was never ordered"))
    }

    pub(crate) async fn find_hosted_client(&self, state: &Snapshot, runtime: &Address, reference: Option<&ObjectReference>) -> Result<Option<HostedClient<'run>>, DeploymentError> {
        let Some((configuration, reference)) = state.hosted_server(runtime).zip(reference) else { return Ok(None) };
        let client = ServerClient::open(configuration.service(&self.accounts).await?, reference).await?;
        Ok(client.map(|client| HostedClient { run: self.run, configuration: configuration.clone(), client }))
    }

    pub(crate) async fn administer_former<T>(
        &self,
        state: &Snapshot,
        runtime: &Address,
        reference: Option<&ObjectReference>,
        work: impl AsyncFnOnce(Administration<'_>) -> Result<T, DeploymentError>,
    ) -> Result<Option<T>, DeploymentError> {
        let hosted = self.run.bounded(async || self.find_hosted_client(state, runtime, reference).await).await?;
        OptionFuture::from(hosted.as_ref().map(|hosted| Box::pin(hosted.administer(state, None, work)))).await.transpose()
    }

    pub(crate) async fn hosted_copy(&self, state: &Snapshot, runtime: &Address, order: &CopyOrder, copy: &ObjectReference) -> Result<HostedClient<'run>, DeploymentError> {
        let configuration = state.hosted_server(runtime).ok_or_else(|| refused(runtime, "has no recorded database"))?;
        let client = order.open(configuration.service(&self.accounts).await?, copy).await?;
        let client = client.ok_or_else(|| refused(runtime, format!("has lost its copy {}, which is gone at the supplier", copy.identity.id)))?;
        Ok(HostedClient { run: self.run, configuration: configuration.clone(), client })
    }
}

// --- [LOGINS]

fn recorded_password<'state>(state: &'state Snapshot, instance: &Name) -> Option<&'state SecretString> { Some(&state.services.instances.get(instance)?.administrator()?.password) }

// --- [TRUST]

pub(crate) fn tls(trust: Trust) -> Tls {
    match trust {
        Trust::Authority(certificates) => Tls::Authority(certificates),
        Trust::Server(certificates) => Tls::Server(certificates),
        Trust::PublicRoots => Tls::PublicRoots,
        Trust::Unknown => Tls::Require,
    }
}
