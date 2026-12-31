use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use secrecy::SecretString;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::ObjectReference;
use zirbana_jobs::postgres::restoration::RelayProgress;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_managed_databases::copies::{Copied, CopyOrder, Cutoff};
use zirbana_managed_databases::pools::{Allotment, PooledDatabase, Pooler, Request};
use zirbana_managed_databases::servers::{AdministratorSource, Endpoint, Point, Route};
use zirbana_managed_databases::{Administrator, ServerClient, Trust};
use zirbana_placement::catalog::Generated;
use zirbana_placement::services::Instance;
use zirbana_postgres::connection::{Connection, NamedPool, Tls};
use zirbana_postgres::{Hosting, Server};
use zirbana_provisioning::execution::Step;

use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::Administration;
use crate::services::postgres::queues::{self, exchange::MessageExchange};
use crate::services::postgres::{self, ServerRequest};
use crate::state::Snapshot;
use crate::state::record::InstanceRecord;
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
            AdministratorSource::Caller => state.services.stored(self.configuration.name())?.secret(Generated::Password).map(drop)?,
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
        let (schema, shares) = (&Schema::default(), &state.services.stored(self.configuration.name())?.ownership()?.shares);
        let reading = async |server: Administration<'_>| {
            let present = server.other_databases(&BTreeSet::new()).await?;
            let copied = stream::iter(present.into_iter().filter(|database| shares.contains_key(database))).then(async |database| {
                let progress = queues::session(&server, &database, async |connection| schema.relay_progress(connection, None).await).await?;
                Ok::<_, DeploymentError>(progress.map(|progress| (database, progress)))
            });
            copied.try_filter_map(async |read| Ok(read)).try_collect().await
        };
        self.administer(state, Some(step), reading).await
    }

    // --- [POOLS]

    pub(crate) async fn pool(
        &self,
        server: &Server<'_>,
        (database, previous_database): (&str, Option<&str>),
        ((user, password), former): ((&str, &SecretString), &str),
        size: NonZero<u32>,
    ) -> Result<Option<NamedPool>, DeploymentError> {
        let (request, former) = (Request { server: &self.server, database, previous_database, user, size }, Some(former).filter(|former| *former != user));
        let Some(PooledDatabase { endpoint: Endpoint { host, port, .. }, database }) = self.pooler(Route::Public).serve(request, former).await? else { return Ok(None) };
        let login = Connection { host: &host, port, user, password, database: &database, ..server.administrator };
        login.with_session(async |_| Ok(())).await?;
        Ok(Some(NamedPool { host, port, database }))
    }

    pub(crate) async fn divide_pools<'role>(
        &self,
        stored: InstanceRecord<'role>,
        sizes: impl IntoIterator<Item = (&'role str, u64)>,
        total: u64,
    ) -> Result<BTreeMap<&'role str, NonZero<u32>>, DeploymentError> {
        let (roles, allotments): (Vec<_>, Vec<_>) = allotments(stored, sizes).unzip();
        let sizes = self.pooler(Route::Public).divide(&allotments, total).await?.ok_or_else(|| {
            let address = stored.instance.address(stored.name).child(Segment::Runtime);
            refused(&address, "has no connection left for another pool, as the pools of its other apps hold them all. An `apply` of the whole environment divides them again")
        })?;
        Ok(iter::zip(roles, sizes).collect())
    }

    pub(crate) async fn settle_pools<'role>(&self, stored: InstanceRecord<'role>, sizes: impl IntoIterator<Item = (&'role str, u64)>, total: u64) -> Result<(), DeploymentError> {
        Ok(self.pooler(Route::Public).resize(&allotments(stored, sizes).map(|(_, allotment)| allotment).collect::<Vec<_>>(), total).await?)
    }

    pub(crate) async fn close_pools(&self, users: impl IntoIterator<Item: AsRef<str>>) -> Result<(), DeploymentError> {
        let failures = self.pooler(Route::Public).close(users).await;
        DeploymentError::all(failures.into_iter().map(|(pool, error)| DeploymentError::from(error).during(format!("remove pool {pool}"))))
    }

    pub(crate) async fn pool_sizes<P>(&self, server: &Server<'_>, (instance, exchange): (&Instance<P>, &MessageExchange), state: &Snapshot) -> Result<BTreeMap<String, u64>, DeploymentError> {
        match self.pooler(Route::Public) {
            Pooler::Logins(_) => {
                let stored = state.services.stored(self.configuration.name())?;
                let sizes = ServerRequest::retaining(stored, state, exchange, &instance.shares).pool_sizes(server).await?;
                Ok(sizes.into_iter().chain(instance.shares.iter().flat_map(queues::producers).map(|sender| (sender.role.clone(), 1))).collect())
            }
            Pooler::Absent | Pooler::Endpoint(_) => Ok(BTreeMap::new()),
        }
    }

    pub(crate) async fn join_pools(&self, logins: &[(&str, &str, &str)], sizes: &BTreeMap<String, u64>) -> Result<(), DeploymentError> {
        self.close_pools(logins.iter().map(|(_, former, _)| former)).await?;
        let staying = logins.iter().filter_map(|&(role, _, next)| Some(Allotment { users: vec![next], size: connections(*sizes.get(role)?)? })).collect::<Vec<_>>();
        Ok(self.pooler(Route::Public).resize(&staying, sizes.values().sum()).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CLIENTS]

impl HostedServer {
    pub(super) async fn open<'run>(&self, operator: &Operator<'run>, reference: &ObjectReference) -> Result<Option<HostedClient<'run>>, DeploymentError> {
        let client = ServerClient::open(self.service(&operator.accounts).await?, reference).await?;
        Ok(client.map(|client| HostedClient { run: operator.run, configuration: self.clone(), client }))
    }
}

impl<'run> Operator<'run> {
    pub(crate) async fn hosted_client(&self, state: &Snapshot, runtime: &Address) -> Result<HostedClient<'run>, DeploymentError> {
        let client = self.find_hosted_client(state, runtime, state.object(runtime)).await?;
        client.ok_or_else(|| refused(runtime, "is gone at its supplier, or was never ordered"))
    }

    pub(crate) async fn find_hosted_client(&self, state: &Snapshot, runtime: &Address, reference: Option<&ObjectReference>) -> Result<Option<HostedClient<'run>>, DeploymentError> {
        match state.hosted_server(runtime).zip(reference) {
            Some((configuration, reference)) => configuration.open(self, reference).await,
            None => Ok(None),
        }
    }

    pub(crate) async fn hosted_copy(&self, state: &Snapshot, runtime: &Address, order: &CopyOrder, copy: &ObjectReference) -> Result<HostedClient<'run>, DeploymentError> {
        let configuration = state.hosted_server(runtime).ok_or_else(|| refused(runtime, "has no recorded database"))?;
        let client = order.open(configuration.service(&self.accounts).await?, copy).await?;
        let client = client.ok_or_else(|| refused(runtime, format!("has lost its copy {}, which is gone at the supplier", copy.identity.id)))?;
        Ok(HostedClient { run: self.run, configuration: configuration.clone(), client })
    }
}

// --- [LOGINS]

fn recorded_password<'state>(state: &'state Snapshot, instance: &Name) -> Option<&'state SecretString> { state.services.instances.get(instance)?.secrets.get(&Generated::Password) }

pub(super) fn users<'user>(InstanceRecord { instance, .. }: InstanceRecord<'user>, role: &'user str) -> Vec<&'user str> {
    let issued = [&instance.credentials.logins, &instance.credentials.overlapping_logins].into_iter().filter_map(|logins| Some(logins.get(role)?.user.as_str()));
    iter::once(role).chain(issued).unique().collect()
}

fn allotments<'role>(stored: InstanceRecord<'role>, sizes: impl IntoIterator<Item = (&'role str, u64)>) -> impl Iterator<Item = (&'role str, Allotment<'role>)> {
    sizes.into_iter().filter_map(move |(role, size)| Some((role, Allotment { users: users(stored, role), size: connections(size)? })))
}

pub(super) fn connections(count: u64) -> Option<NonZero<u32>> { NonZero::new(u32::try_from(count).ok()?) }

// --- [TRUST]

pub(crate) fn tls(trust: Trust) -> Tls {
    match trust {
        Trust::Authority(certificates) => Tls::Authority(certificates),
        Trust::Server(certificates) => Tls::Server(certificates),
        Trust::PublicRoots => Tls::PublicRoots,
        Trust::Unknown => Tls::Require,
    }
}
