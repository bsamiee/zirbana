use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use zirbana::reference::{Address, Segment};
use zirbana_managed_databases::pools::{Allotment, PooledDatabase, Pooler};
use zirbana_managed_databases::servers::{Endpoint, Route};
use zirbana_postgres::Server;
use zirbana_postgres::connection::{Connection, NamedPool};
use zirbana_postgres::roles::{IssuedLogin, Login, connection_limits::ConnectionLimits};

use super::HostedClient;
use crate::DeploymentError;
use crate::errors::refused;
use crate::services::postgres::{DatabaseRequest, ServerRequest, queues};
use crate::state::Claim;
use crate::state::record::InstanceRecord;
use crate::state::work::servers::PoolAccess;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Pools<'run> {
    hosted: &'run HostedClient<'run>,
    stored: InstanceRecord<'run>,
    sizes: BTreeMap<String, u64>,
    total: u64,
    allotted: Option<BTreeMap<String, NonZero<u32>>> = None,
}

impl<'run> Pools<'run> {
    pub(crate) fn new(hosted: &'run HostedClient<'run>, request: &ServerRequest<'run>, limits: &ConnectionLimits<'_>) -> Self {
        let (selected, others): (Vec<_>, Vec<_>) = request.databases.iter().partition(|request| request.is_selected);
        let others = others.into_iter().filter(|_| !selected.is_empty()).map(|request| request.roles.writer.as_str()).collect::<BTreeSet<_>>();
        let sizes = limits.pooled.iter().filter(|(role, _)| !others.contains(*role)).map(|(role, size)| ((*role).to_owned(), *size)).collect();
        let senders = request.databases.iter().flat_map(|request| queues::producers(request.share)).count() as u64;
        Self { hosted, stored: request.stored, sizes, total: limits.pooled.values().sum::<u64>() + senders, .. }
    }

    pub(crate) async fn divide(self, staying: impl Iterator<Item = &str>) -> Result<Self, DeploymentError> {
        let sizes = self.sizes.iter().map(|(role, size)| (role.as_str(), *size)).chain(staying.map(|role| (role, self.total)));
        let (roles, allotments): (Vec<_>, Vec<_>) = self.allotments(sizes).unzip();
        let divided = self.hosted.pooler(Route::Public).divide(&allotments, self.total).await?;
        let allotted = divided.map(|sizes| iter::zip(roles.into_iter().map(str::to_owned), sizes).collect());
        Ok(Self { allotted, ..self })
    }

    pub(crate) async fn settle(&self) -> Result<(), DeploymentError> {
        let allotments = self.allotments(self.sizes.iter().map(|(role, size)| (role.as_str(), *size))).map(|(_, allotment)| allotment);
        Ok(self.hosted.pooler(Route::Public).resize(&allotments.collect::<Vec<_>>(), self.total).await?)
    }

    fn allotted(&self, role: &str) -> Result<Option<NonZero<u32>>, DeploymentError> {
        let exhausted = "has no connection left for another pool, as the pools of its other apps hold them all. An `apply` of the whole environment divides them again";
        Ok(self.allotted.as_ref().ok_or_else(|| refused(&self.runtime(), exhausted))?.get(role).copied())
    }

    fn allotments<'role>(&'role self, sizes: impl Iterator<Item = (&'role str, u64)>) -> impl Iterator<Item = (&'role str, Allotment<'role>)> {
        sizes.filter_map(move |(role, size)| Some((role, self.allotment(role, NonZero::new(u32::try_from(size).ok()?)?))))
    }

    fn allotment<'role>(&'role self, role: &'role str, size: NonZero<u32>) -> Allotment<'role> { Allotment { users: self.stored.instance.users(role).collect(), size } }

    fn runtime(&self) -> Address { self.stored.instance.address(self.stored.name).child(Segment::Runtime) }

    // --- [LOGINS]

    pub(in crate::services) async fn open(&self, claim: &Claim, server: &Server<'_>, request: &DatabaseRequest<'_>) -> Result<(), DeploymentError> {
        let (database, writer) = (request.share.object(), request.roles.writer.as_str());
        let size = self.allotted(writer)?.ok_or_else(|| DeploymentError::refused(self.stored.name, format!("has no connection for the pool of {database}")))?;
        let producers = queues::producers(request.share).map(|sender| (sender.role.as_str(), NonZero::<u32>::MIN));
        let opening = stream::iter(iter::chain([(writer, size)], producers)).then(async |(role, size)| {
            let login = self.stored.login(role)?;
            let pool = self.serve(server, role, login.into(), database, size).await?;
            Ok::<_, DeploymentError>(pool.map(|pool| (login.user.clone(), pool)))
        });
        let opened = opening.try_filter_map(async |pool| Ok(pool)).try_collect().await?;
        self.record(claim, opened, &BTreeSet::new()).await
    }

    pub(crate) async fn close(&self, claim: &Claim, users: &BTreeSet<&str>) -> Result<(), DeploymentError> {
        if users.is_empty() {
            return Ok(());
        }
        self.hosted.close_pools(users).await?;
        self.record(claim, BTreeMap::new(), users).await
    }

    pub(crate) async fn lend(&self, server: &Server<'_>, &IssuedLogin { user, password, database, .. }: &IssuedLogin<'_>) -> Result<Option<NamedPool>, DeploymentError> {
        match self.allotted(user)? {
            Some(size) => self.serve(server, user, Login { user, password }, database, size).await,
            None => Ok(None),
        }
    }

    async fn serve(&self, server: &Server<'_>, role: &str, Login { user, password }: Login<'_>, database: &str, size: NonZero<u32>) -> Result<Option<NamedPool>, DeploymentError> {
        let pooled = self.hosted.pooler(Route::Public).serve(user, database, &self.allotment(role, size)).await?;
        let Some(PooledDatabase { endpoint: Endpoint { host, port, .. }, database }) = pooled else { return Ok(None) };
        let login = Connection { host: &host, port, user, password, database: &database, ..server.administrator };
        login.with_session(async |_| Ok(())).await?;
        Ok(Some(NamedPool { host, port, database }))
    }

    // --- [RECORDS]

    async fn record(&self, claim: &Claim, opened: BTreeMap<String, NamedPool>, closed: &BTreeSet<&str>) -> Result<(), DeploymentError> {
        let (runtime, reference) = (self.runtime(), &self.hosted.reference);
        let access = match self.hosted.pooler(Route::Public) {
            Pooler::Absent => PoolAccess::Direct,
            Pooler::Endpoint(Endpoint { host, port, .. }) => PoolAccess::Pooler { host: host.clone(), port: *port },
            Pooler::Logins(_) => PoolAccess::Logins(opened),
        };
        let recording = claim.try_update(|next| {
            let held = next.services.instances.get(self.stored.name).into_iter().flat_map(|held| held.logins.keys().flat_map(|role| held.users(role)));
            let users = held.filter(|user| !closed.contains(user)).map(str::to_owned).collect::<BTreeSet<_>>();
            let serving = next.serving_mut(&runtime, reference).ok_or_else(|| refused(&runtime, "is served by another server since its databases were made. Run `apply` again"))?;
            serving.details.pools = Some(access.after(serving.details.pools.take(), |user| users.contains(user)));
            Ok::<_, DeploymentError>(())
        });
        recording.await
    }
}
