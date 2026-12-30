use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use secrecy::SecretString;
use tokio_util::task::TaskTracker;
use zirbana::reference::Address;
use zirbana_accounts::{ObjectReference, Observation, Supplier};
use zirbana_jobs::postgres::restoration::RelayProgress;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_managed_databases::admission::Opening;
use zirbana_managed_databases::copies::{Copied, CopyOrder, Cutoff};
use zirbana_managed_databases::pools::{Allotment, PooledDatabase, Pooler, Pooling, Tenant};
use zirbana_managed_databases::servers::{Access, Administrator, AdministratorSource, Connection, Endpoint, Point, Route, Server, Trust};
use zirbana_placement::catalog::Generated;
use zirbana_placement::services::Instance;
use zirbana_postgres::connection::{self, NamedPool, Tls};
use zirbana_provisioning::execution::Step;

use crate::DeploymentError;
use crate::accounts::providers::Databases;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::postgres::queues::{self, exchange::MessageExchange};
use crate::services::postgres::{self, DatabaseRequest};
use crate::state::Snapshot;
use crate::state::work::Infrastructure;
use crate::state::work::servers::HostedServer;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DEADLINES]

#[derive(derive_more::From)]
pub(crate) enum Deadline<'run, 'step> {
    Command(Option<&'run Run>),
    Provisioning(&'run Step<'step, Infrastructure, DeploymentError>),
}

impl Deadline<'_, '_> {
    async fn admit(&self) -> Result<(), DeploymentError> {
        match self {
            Self::Command(Some(run)) => run.interrupted().now_or_never().map_or(Ok(()), |cancel| Err(run.ended(cancel))),
            Self::Command(None) => Ok(()),
            Self::Provisioning(step) => Ok(step.admit().await.map(drop)?),
        }
    }

    async fn bounded<T>(&self, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        match self {
            Self::Command(Some(run)) => run.bounded(work).await,
            Self::Command(None) => work().await,
            Self::Provisioning(step) => step.bounded(work()).await?,
        }
    }
}

// --- [SERVERS]

pub(crate) struct Opened {
    pub configuration: HostedServer,
    pub account: Arc<dyn Databases>,
    pub held: ObjectReference,
    pub firewall: ObjectReference,
    pub server: Observation<Server>,
    pub(super) cleanups: TaskTracker,
}

impl Opened {
    pub(crate) async fn of(operator: &Operator<'_>, state: &Snapshot, address: &Address, object: Option<&ObjectReference>) -> Result<Option<Self>, DeploymentError> {
        let Some((configuration, object)) = state.hosted_server(address).zip(object) else { return Ok(None) };
        let account = configuration.account(operator.supplier_accounts().await?).await?;
        let server = (&*account as &dyn Supplier<Server>).recorded(object).await?;
        Ok(server.map(|server| Self { configuration: configuration.clone(), account, held: object.clone(), firewall: object.clone(), server, cleanups: operator.cleanups.clone() }))
    }

    // --- [COPIES]

    pub(crate) async fn order_copy(&self, address: &Address, point: Point, state: &Snapshot) -> Result<CopyOrder, DeploymentError> {
        let Self { configuration, account, held, server, .. } = self;
        match account.capabilities().administrator {
            AdministratorSource::Caller => state.services.stored(configuration.name())?.secret(Generated::Password).map(drop)?,
            AdministratorSource::SecretStore | AdministratorSource::Supplier => (),
        }
        server.observed.endpoint(Route::Public).ok_or_else(|| refused(address, "has no public endpoint, by which this computer could sign in to a copy of it"))?;
        Ok(CopyOrder::prepare(&**account, held, point).await?)
    }

    pub(crate) async fn copy(operator: &Operator<'_>, state: &Snapshot, address: &Address, order: &CopyOrder, copy: &ObjectReference) -> Result<Self, DeploymentError> {
        let opened = Self::of(operator, state, address, Some(copy)).await?;
        let opened = opened.ok_or_else(|| refused(address, format!("has lost its copy {}, which is gone at the supplier", copy.identity.id)))?;
        Ok(Self { firewall: order.firewall(copy).clone(), ..opened })
    }

    pub(crate) async fn complete_copy(self, address: &Address, order: &CopyOrder, state: &Snapshot, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(Self, Cutoff), DeploymentError> {
        self.configuration.require_version(address, &self.server)?;
        let request = self.held.owner.ok_or_else(|| refused(address, "has a copy without a recorded order"))?;
        let completing = order.complete(&*self.account, &self.held, self.recorded_password(state), request, step.remaining()?);
        let Copied { server, cutoff, .. } = step.bounded(completing).await??;
        Ok((Self { server, ..self }, cutoff))
    }

    pub(crate) async fn complete_restore(self, address: &Address, order: &CopyOrder, state: &Snapshot, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Self, DeploymentError> {
        let (restored, _) = self.complete_copy(address, order, state, step).await?;
        let (roles, clients) = state.valid_clients(restored.configuration.name())?;
        let valid = roles.iter().chain(clients.iter().map(|client| &client.login)).map(|login| login.user).collect();
        restored.end_other_logins(state, &valid, step).await?;
        Ok(restored)
    }

    pub(crate) async fn end_other_logins<'run, 'step: 'run>(&self, state: &Snapshot, valid: &BTreeSet<&str>, deadline: impl Into<Deadline<'run, 'step>>) -> Result<(), DeploymentError> {
        self.administer(state, const { NonZero::<usize>::MIN }, deadline, async |server, _| Ok(server.end_other_logins(valid).await.map(drop)?)).await
    }

    // --- [QUEUES]

    pub(crate) async fn relay_progress<'run, 'step: 'run>(&self, state: &Snapshot, deadline: impl Into<Deadline<'run, 'step>>) -> Result<BTreeMap<String, RelayProgress>, DeploymentError> {
        let (schema, shares) = (&Schema::default(), &state.services.stored(self.configuration.name())?.ownership()?.shares);
        let reading = async |server: zirbana_postgres::Server<'_>, _: &Connection| {
            let present = server.other_databases(&BTreeSet::new()).await?;
            let copied = stream::iter(present.into_iter().filter(|database| shares.contains_key(database))).then(async |database| {
                let progress = queues::session(&server, &database, None, async |connection| schema.relay_progress(connection, None).await).await?;
                Ok::<_, DeploymentError>(progress.map(|progress| (database, progress)))
            });
            copied.try_filter_map(async |read| Ok(read)).try_collect().await
        };
        self.administer(state, const { NonZero::<usize>::MIN }, deadline, reading).await
    }

    // --- [SESSIONS]

    fn recorded_password<'state>(&self, state: &'state Snapshot) -> Option<&'state SecretString> { state.services.instances.get(self.configuration.name())?.secrets.get(&Generated::Password) }

    pub(crate) async fn administer<'run, 'step: 'run, T>(
        &self,
        state: &Snapshot,
        bound: NonZero<usize>,
        deadline: impl Into<Deadline<'run, 'step>>,
        work: impl AsyncFnOnce(zirbana_postgres::Server<'_>, &Connection) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let Self { account, firewall, server, cleanups, .. } = self;
        let (deadline, servers) = (deadline.into(), &**account as &dyn Access);
        let Administrator { connection: access, login, database } = deadline.bounded(async || Ok(servers.administrator(server, Route::Public, self.recorded_password(state)).await?)).await?;
        let (Endpoint { host, port, .. }, tls) = (&access.endpoint, tls(access.trust.clone()));
        let administrator = connection::Connection { host, port: *port, tls: &tls, user: &login.user, password: &login.password, database: &database, .. };
        deadline.admit().await?;
        let opening = Opening::start(cleanups, Arc::<dyn Databases>::clone(account), firewall, server, &access.endpoint, None);
        let session = async || work(postgres::server(administrator, zirbana_postgres::Hosting::Managed, bound), &access).await;
        let (worked, withdrawn) = deadline.bounded(async || Ok(opening.during(Duration::from_mins(5), session).await)).await?;
        DeploymentError::cleaned(worked, withdrawn.map_err(DeploymentError::from))
    }

    // --- [POOLS]

    pub(crate) fn pooler(&self) -> Pooler<'_> { (&*self.account as &dyn Pooling).pooler(&self.held, &self.server, Route::Public) }

    pub(crate) async fn pool(
        &self,
        server: &zirbana_postgres::Server<'_>,
        (database, previous_database): (&str, Option<&str>),
        ((user, password), former): ((&str, &SecretString), &str),
        size: NonZero<u32>,
    ) -> Result<Option<NamedPool>, DeploymentError> {
        let tenant = Tenant { database, previous_database, user, former_user: Some(former).filter(|former| *former != user), size };
        let Some(PooledDatabase { endpoint: Endpoint { host, port, .. }, database }) = self.pooler().serve(&tenant).await? else { return Ok(None) };
        let login = connection::Connection { host: &host, port, user, password, database: &database, ..server.administrator };
        login.with_session(async |_| Ok(())).await?;
        Ok(Some(NamedPool { host, port, database }))
    }

    pub(crate) async fn close_pools(&self, users: impl IntoIterator<Item: AsRef<str>>) -> Result<(), DeploymentError> {
        let failures = self.pooler().close(users).await;
        DeploymentError::all(failures.into_iter().map(|(pool, error)| DeploymentError::from(error).during(format!("remove pool {pool}"))))
    }

    pub(crate) async fn pool_sizes<P>(
        &self,
        server: &zirbana_postgres::Server<'_>,
        (instance, exchange): (&Instance<P>, &MessageExchange),
        state: &Snapshot,
    ) -> Result<BTreeMap<String, u64>, DeploymentError> {
        let requests = instance.shares.iter().filter_map(|share| DatabaseRequest::new(share, state)).collect::<Vec<_>>();
        match self.pooler() {
            Pooler::Logins(_) => {
                let sizes = postgres::pool_sizes(server, state.services.stored(self.configuration.name())?, &requests, (state, exchange)).await?;
                let senders = instance.shares.iter().flat_map(queues::producers).map(|sender| (sender.role.clone(), 1));
                Ok(sizes.into_iter().chain(senders).collect())
            }
            Pooler::Absent | Pooler::Endpoint(_) => Ok(BTreeMap::new()),
        }
    }

    pub(crate) async fn join_pools(&self, logins: &[(&str, &str, &str)], sizes: &BTreeMap<String, u64>) -> Result<(), DeploymentError> {
        self.close_pools(logins.iter().map(|(_, former, _)| former)).await?;
        let staying = logins.iter().filter_map(|&(role, _, next)| Some(Allotment { users: vec![next], size: NonZero::new(u32::try_from(*sizes.get(role)?).ok()?)? })).collect::<Vec<_>>();
        Ok(self.pooler().resize(&staying, sizes.values().sum()).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn tls(trust: Trust) -> Tls {
    match trust {
        Trust::Authority(certificates) => Tls::Authority(certificates),
        Trust::Server(certificates) => Tls::Server(certificates),
        Trust::PublicRoots => Tls::PublicRoots,
        Trust::Unknown => Tls::Require,
    }
}
