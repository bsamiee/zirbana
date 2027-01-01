use core::{iter, num::NonZero, ops::RangeInclusive, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use secrecy::SecretString;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::ObjectReference;
use zirbana_jobs::postgres::restoration::RelayProgress;
use zirbana_managed_databases::copies::{Copied, CopyOrder};
use zirbana_managed_databases::pools::{self, Allotment, PooledDatabase};
use zirbana_managed_databases::servers::{Endpoint, Point, Route};
use zirbana_managed_databases::{Access, ServerClient};
use zirbana_postgres::connection::{Connection, NamedPool};
use zirbana_postgres::roles::{Login, connection_limits::ConnectionLimits};
use zirbana_postgres::{Hosting, Server};
use zirbana_provisioning::execution::Step;

use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Context;
use crate::services::Administration;
use crate::services::postgres::{self, DatabaseRequest, ServerRequest, queues};
use crate::state::record::InstanceRecord;
use crate::state::work::Infrastructure;
use crate::state::work::servers::HostedServer;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Deref)]
pub(crate) struct HostedClient<'run> {
    pub(super) run: &'run Run,
    pub(crate) configuration: HostedServer,
    #[deref]
    pub(crate) client: ServerClient,
}

impl HostedClient<'_> {
    pub(crate) async fn order_copy(&self, point: Point, expires_at: Option<Timestamp>) -> Result<CopyOrder, DeploymentError> {
        self.server.observed.endpoint(Route::Public).ok_or_else(|| refused(&self.configuration.address(), "has no public endpoint, by which this computer could sign in to a copy of it"))?;
        Ok(CopyOrder::prepare(&self.client, point, expires_at).await?)
    }

    pub(crate) async fn administer<T>(&self, step: Option<&Step<'_, Infrastructure>>, work: impl AsyncFnOnce(Administration<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let session = async |Access { endpoint: Endpoint { host, port, .. }, transport, login, database }: &Access| {
            let administrator = Connection { host, port: *port, tls: transport, user: &login.user, password: &login.password, database, .. };
            work(Administration { server: postgres::server(administrator, Hosting::Managed, self.run.parallel), hosted: Some(self) }).await
        };
        let administering = async || {
            OptionFuture::from(step.map(Step::admit)).await.transpose()?;
            Ok::<_, DeploymentError>(self.client.administer(&self.run.cleanups, Route::Public, Duration::from_mins(5), session).await)
        };
        let (worked, withdrawn) = match step {
            Some(step) => step.bounded(administering()).await??,
            None => self.run.bounded(administering).await?,
        };
        DeploymentError::cleaned(worked, withdrawn.map_err(DeploymentError::from))
    }

    pub(crate) async fn relay_progress(&self, state: &Snapshot, step: &Step<'_, Infrastructure>) -> Result<BTreeMap<String, RelayProgress>, DeploymentError> {
        let shares = &state.services.stored(self.configuration.name())?.ownership()?.shares;
        let reading = async |server: Administration<'_>| {
            let present = server.other_databases(&BTreeSet::new()).await?;
            let copied = stream::iter(present.into_iter().filter(|database| shares.contains_key(database))).then(async |database| {
                let progress = queues::session(&server, &database, async |connection, schema| schema.relay_progress(connection).await).await?;
                Ok::<_, DeploymentError>(progress.map(|progress| (database, progress)))
            });
            copied.try_filter_map(async |read| Ok(read)).try_collect().await
        };
        self.administer(Some(step), reading).await
    }
}

pub(crate) struct Pools<'run> {
    stored: InstanceRecord<'run>,
    divided: Option<pools::Pools<'run>>,
}

impl<'run> Pools<'run> {
    pub(crate) async fn divide(server: &Administration<'run>, request: &ServerRequest<'run>, limits: &ConnectionLimits<'_>, leaving: &[&str]) -> Result<Self, DeploymentError> {
        let stored = request.stored;
        let Some(hosted) = server.hosted else { return Ok(Self { stored, divided: None }) };
        let (selected, others): (Vec<_>, Vec<_>) = request.databases.iter().partition(|request| request.is_selected);
        let others = others.into_iter().filter(|_| !selected.is_empty()).map(|request| request.roles.writer.as_str()).collect::<BTreeSet<_>>();
        let senders = request.databases.iter().flat_map(|request| queues::producers(request.share)).map(|sender| (sender.role.as_str(), 1)).collect::<Vec<_>>();
        let total = limits.pooled.values().sum::<u64>() + senders.len() as u64;
        let sizes = limits.pooled.iter().filter(|(role, _)| !others.contains(*role)).map(|(role, size)| (*role, *size)).chain(senders);
        let allotments = sizes.filter_map(|(role, size)| {
            let user = stored.instance.login(role).map_or(role, |login| login.user.as_str());
            Some(Allotment { user, others: stored.instance.users(role).filter(|other| *other != user).collect(), size: NonZero::new(u32::try_from(size).ok()?)? })
        });
        let divided = hosted.divide_pools(Route::Public, &allotments.collect::<Vec<_>>(), leaving, total).await?;
        Ok(Self { stored, divided: Some(divided) })
    }

    pub(crate) async fn serve(&self, server: &Server<'_>, Login { user, password }: Login<'_>, database: &str) -> Result<Option<NamedPool>, DeploymentError> {
        let pooled = OptionFuture::from(self.divided.as_ref().map(|divided| divided.serve(user, database))).await.transpose().map_err(|error| match error.refusal() {
            Some(pools::EXHAUSTED) =>
                refused(&self.stored.address(), "has no connection left for another pool, as those of its other apps hold them all. An `apply` of the whole environment divides them again"),
            _ => error.into(),
        });
        let Some(PooledDatabase { endpoint: Endpoint { host, port, .. }, database }) = pooled?.flatten() else { return Ok(None) };
        let login = Connection { host: &host, port, user, password, database: &database, ..server.administrator };
        login.with_session(async |_| Ok(())).await?;
        Ok(Some(NamedPool { host, port, database }))
    }

    pub(in crate::services) async fn open(&self, claim: &Claim, server: &Server<'_>, request: &DatabaseRequest<'_>) -> Result<(), DeploymentError> {
        let Some(hosted) = self.divided.as_ref().map(|divided| divided.client) else { return Ok(()) };
        let roles = iter::chain([request.roles.writer.as_str()], queues::producers(request.share).map(|sender| sender.role.as_str()));
        let opening = stream::iter(roles).then(async |role| {
            let login = self.stored.login(role)?;
            let pool = self.serve(server, login.into(), request.share.object()).await?;
            Ok::<_, DeploymentError>(pool.map(|pool| (login.user.clone(), pool)))
        });
        let opened = opening.try_filter_map(async |pool| Ok(pool)).try_collect::<BTreeMap<_, _>>().await?;
        let recording = claim.try_update(|next| {
            let held = next.services.instances.get(self.stored.name).into_iter().flat_map(|held| held.logins.keys().flat_map(|role| held.users(role)));
            let (users, runtime) = (held.map(str::to_owned).collect::<BTreeSet<_>>(), self.stored.address().child(Segment::Runtime));
            let serving = next.serving_mut(&runtime, &hosted.reference).ok_or_else(|| refused(&runtime, "is served by another server since its databases were made. Run `apply` again"))?;
            let former = serving.details.pools.take().into_iter().flatten().filter(|(user, _)| users.contains(user));
            serving.details.pools = Some(former.chain(opened).collect());
            Ok::<_, DeploymentError>(())
        });
        recording.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Context<'run> {
    pub(crate) async fn hosted_client(&self, state: &Snapshot, runtime: &Address) -> Result<HostedClient<'run>, DeploymentError> {
        let client = self.find_hosted_client(state, runtime, state.object(runtime)).await?;
        client.ok_or_else(|| refused(runtime, "is gone at its supplier, or was never ordered"))
    }

    async fn find_hosted_client(&self, state: &Snapshot, runtime: &Address, reference: Option<&ObjectReference>) -> Result<Option<HostedClient<'run>>, DeploymentError> {
        let opening = state.hosted_server(runtime).zip(reference).map(|(configuration, reference)| self.open_hosted_client(state, configuration.clone(), reference));
        Ok(OptionFuture::from(opening).await.transpose()?.flatten())
    }

    async fn open_hosted_client(&self, state: &Snapshot, configuration: HostedServer, reference: &ObjectReference) -> Result<Option<HostedClient<'run>>, DeploymentError> {
        let client = ServerClient::open(configuration.service(&self.accounts).await?, reference).await?;
        let administrator = state.services.instances.get(configuration.name()).and_then(|held| held.administrator());
        let password = administrator.map(|login| SecretString::clone(&login.password));
        Ok(client.map(|client| HostedClient { run: self.run, configuration, client: ServerClient { password, ..client } }))
    }

    pub(crate) async fn complete_copy(
        &self,
        state: &Snapshot,
        configuration: HostedServer,
        order: &CopyOrder,
        copy: &ObjectReference,
        step: &Step<'_, Infrastructure>,
    ) -> Result<(HostedClient<'run>, Access, RangeInclusive<Timestamp>), DeploymentError> {
        let address = configuration.address();
        let request = copy.owner.ok_or_else(|| refused(&address, "has a copy without a recorded order"))?;
        let hosted = self.open_hosted_client(state, configuration, copy).await?;
        let hosted = hosted.ok_or_else(|| refused(&address, format!("has lost its copy {}, which is gone at the supplier", copy.identity.id)))?;
        hosted.configuration.require_version(&address, &hosted.server)?;
        let Copied { client, administrator, cutoff } = step.bounded(order.complete(hosted.client, request, step.remaining()?)).await??;
        Ok((HostedClient { client, ..hosted }, administrator, cutoff))
    }

    pub(crate) async fn administer_former<T>(
        &self,
        state: &Snapshot,
        runtime: &Address,
        reference: Option<&ObjectReference>,
        work: impl AsyncFnOnce(Administration<'_>) -> Result<T, DeploymentError>,
    ) -> Result<Option<T>, DeploymentError> {
        let hosted = self.run.bounded(async || self.find_hosted_client(state, runtime, reference).await).await?;
        OptionFuture::from(hosted.as_ref().map(|hosted| Box::pin(hosted.administer(None, work)))).await.transpose()
    }
}

impl Administration<'_> {
    pub(crate) async fn close_pools(&self, users: impl IntoIterator<Item: AsRef<str>>) -> Result<(), DeploymentError> {
        let Some(hosted) = self.hosted else { return Ok(()) };
        let failures = hosted.client.close_pools(users).await;
        DeploymentError::all(failures.into_iter().map(|(pool, error)| DeploymentError::from(error).during(format!("remove pool {pool}"))))
    }
}
