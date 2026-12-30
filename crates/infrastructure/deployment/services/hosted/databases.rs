use core::{iter, mem, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{ObjectReference, Supplier};
use zirbana_managed_databases::pools::{Allotment, Pooler};
use zirbana_managed_databases::servers::{Connection, Endpoint, Server};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, Instance, Share};
use zirbana_postgres::connection::NamedPool;
use zirbana_postgres::installation::IDLE_IN_TRANSACTION;
use zirbana_provisioning::execution::Step;

use super::planning::Change;
use super::sessions::Opened;
use crate::DeploymentError;
use crate::application::task::intend_seeds;
use crate::errors::{refused, unsupported_by};
use crate::operator::Operator;
use crate::services::postgres::queues::{self, exchange::MessageExchange};
use crate::services::postgres::{self, DatabaseRequest, Reconciled};
use crate::state::record::{CredentialKind, InstanceRecord, draw_credentials};
use crate::state::work::databases::Database;
use crate::state::work::servers::PoolAccess;
use crate::state::work::{Infrastructure, Resource};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Shared {
    pub(crate) databases: Vec<(Address, Result<(), DeploymentError>)>,
    pub(crate) reconciled: Reconciled,
}

struct Tenancy<'run> {
    opened: &'run Opened,
    state: &'run Snapshot,
    stored: InstanceRecord<'run>,
    requests: &'run [DatabaseRequest<'run>],
    departed: BTreeSet<&'run str>,
    retires: bool,
}

impl Tenancy<'_> {
    fn total<'size>(&self, sizes: impl Iterator<Item = &'size u64>) -> u64 { sizes.sum::<u64>() + self.requests.iter().flat_map(|request| queues::producers(request.share)).count() as u64 }

    async fn allot(&self, sizes: &BTreeMap<&str, u64>) -> Result<BTreeMap<String, u64>, DeploymentError> {
        let total = self.total(sizes.values());
        let staying = self.requests.iter().filter(|request| request.is_selected).map(|request| request.roles.writer.as_str()).unique();
        let staying = staying.filter_map(|role| Some((role, connections(*sizes.get(role)?)?)));
        let leaving = self.departed.iter().filter(|_| !self.retires).filter_map(|role| Some((*role, connections(total)?)));
        let lent = self.state.lent_logins(self.stored.name).filter_map(|(.., login)| {
            let user = login.credential.as_ref()?.user();
            Some((user, connections(*sizes.get(user)?)?))
        });
        let allotted = self.opened.allot(self.stored, staying.chain(leaving).chain(lent), total).await?;
        Ok(allotted.into_iter().map(|(role, size)| (role.to_owned(), NonZero::<u64>::from(size).get())).collect())
    }

    async fn pools(&self, server: &zirbana_postgres::Server<'_>, request: &DatabaseRequest<'_>, size: Option<u64>) -> Result<Vec<(String, NamedPool)>, DeploymentError> {
        let size = size.and_then(connections).ok_or_else(|| unsupported_by(self.stored.name, "invalid pool size"))?;
        let senders = queues::producers(request.share).map(|sender| (sender.role.as_str(), NonZero::<u32>::MIN));
        let pooling = stream::iter(iter::chain([(request.roles.writer.as_str(), size)], senders)).then(async |tenant| self.pool(server, request, tenant).await);
        Ok(pooling.try_collect::<Vec<_>>().await?.into_iter().flatten().collect())
    }

    async fn pool(&self, server: &zirbana_postgres::Server<'_>, request: &DatabaseRequest<'_>, (role, size): (&str, NonZero<u32>)) -> Result<Option<(String, NamedPool)>, DeploymentError> {
        let (database, logical) = (request.share.object(), request.roles.writer.as_str());
        let prior = self.state.work(&request.share.owner).and_then(Database::work).filter(|prior| prior.name == logical);
        let previous_database = prior.map(|prior| prior.origin.id().unwrap_or(logical));
        let former = self.stored.instance.credentials.overlapping_logins.get(role).map_or(role, |login| login.user.as_str());
        let login @ (user, _) = self.stored.login(role)?;
        let pool = self.opened.pool(server, (database, previous_database), (login, former), size).await?;
        Ok(pool.map(|pool| (user.to_owned(), pool)))
    }
}

impl Opened {
    async fn allot<'role>(&self, stored: InstanceRecord<'_>, sizes: impl IntoIterator<Item = (&'role str, NonZero<u32>)>, total: u64) -> Result<BTreeMap<&'role str, NonZero<u32>>, DeploymentError> {
        let (roles, allotments): (Vec<_>, Vec<_>) = sizes.into_iter().map(|(role, size)| (role, Allotment { users: users(stored, role), size })).unzip();
        let sizes = self.pooler().divide(&allotments, total).await?.ok_or_else(|| {
            let address = stored.instance.address(stored.name).child(Segment::Runtime);
            refused(&address, "has no connection left for another pool, as the pools of its other apps hold them all. An `apply` of the whole environment divides them again")
        })?;
        Ok(iter::zip(roles, sizes).collect())
    }

    pub(crate) async fn divide_pools<'login>(&self, stored: InstanceRecord<'_>, sizes: &BTreeMap<&'login str, u64>, total: u64) -> Result<BTreeMap<&'login str, NonZero<u32>>, DeploymentError> {
        let served = sizes.iter().filter_map(|(login, size)| Some((*login, connections(*size)?)));
        self.allot(stored, served, total).await
    }

    pub(crate) async fn settle_pools<'login>(&self, stored: InstanceRecord<'login>, sizes: impl IntoIterator<Item = (&'login str, u64)>, total: u64) -> Result<(), DeploymentError> {
        let served = sizes.into_iter().filter_map(|(login, size)| Some(Allotment { users: users(stored, login), size: connections(size)? })).collect::<Vec<_>>();
        Ok(self.pooler().resize(&served, total).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SHARES]

pub(crate) async fn share(
    (change, taken): (&Change, Option<ObjectReference>),
    instance: &Instance<Hosting>,
    operator: &Operator<'_>,
    (claim, exchange): (&Claim, &MessageExchange),
    is_included: &dyn Fn(&Address) -> bool,
    retires: bool,
    (bound, step): (NonZero<usize>, &Step<'_, Infrastructure, DeploymentError>),
) -> Result<Shared, DeploymentError> {
    let Operator { document, accounts, cleanups, .. } = operator;
    let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
    let held = taken.or_else(|| change.status.object().cloned()).ok_or_else(|| refused(&address, "has no recorded native identity"))?;
    let account = step.bounded(change.configuration.account(accounts)).await??;
    let server = step.bounded((&*account as &dyn Supplier<Server>).require(&held)).await??;
    change.configuration.require_version(&address, &server)?;
    let firewall = held.clone();
    let opened = Opened { configuration: change.configuration.clone(), account, held, firewall, server, cleanups: cleanups.clone() };
    let logins = instance.shares.iter().flat_map(|share| iter::chain([share.native_name.clone(), engine_role(&share.native_name, EngineRole::Reader)], queues::roles(share))).collect::<BTreeSet<_>>();
    step.bounded(draw_logins(claim, name, &logins)).await??;
    let state = claim.state();
    let recorded = state.services.stored(name)?.instance;
    let mut serving = recorded.clone();
    let current = instance.shares.iter().flat_map(Share::logins).map(|(_, login)| login).collect::<BTreeSet<_>>();
    serving.shares.retain(|login, _| retires || current.contains(login.as_str()));
    let requests = instance.shares.iter().filter_map(|share| Some(DatabaseRequest { is_selected: is_included(&share.owner), ..DatabaseRequest::new(share, &state)? }));
    let requests = requests.update(|desired| _ = desired.settings.entry(IDLE_IN_TRANSACTION.0.to_owned()).or_insert_with(|| IDLE_IN_TRANSACTION.1.to_owned())).collect::<Vec<_>>();
    let unclaimed = unclaimed(instance, &state);
    let departed = postgres::recorded_databases(recorded).filter(|database| unclaimed.contains(*database)).collect();
    let closed = unclaimed.iter().filter(|_| retires).flat_map(|role| users(InstanceRecord { name, instance: recorded }, role)).collect::<BTreeSet<_>>();
    let tenancy = Tenancy { opened: &opened, state: &state, stored: InstanceRecord { name, instance: &serving }, requests: &requests, departed, retires };
    let reconciling = async |server: zirbana_postgres::Server<'_>, _: &Connection| {
        let (pools, databases, divided) = (Mutex::new(BTreeMap::new()), Mutex::new(Vec::new()), Mutex::new(BTreeMap::new()));
        let pooled = async |request: &DatabaseRequest<'_>, size: Option<u64>| {
            let served = tenancy.pools(&server, request, size).await?;
            pools.lock().extend(served);
            Ok(())
        };
        let prepare = async |made: &BTreeSet<&Address>, sizes: &BTreeMap<&str, u64>| {
            let allotted = tenancy.allot(sizes).await?;
            divided.lock().extend(sizes.iter().map(|(login, size)| ((*login).to_owned(), *size)));
            intend_seeds(document, made, claim).await?;
            Ok::<_, DeploymentError>(allotted)
        };
        let settled = |database: &Address, result| databases.lock().push((database.clone(), result));
        let closing = OptionFuture::from(retires.then(|| opened.close_pools(&closed))).await.transpose();
        let (queues, settled) = (exchange.server(instance.name()), (!retires).then_some(settled));
        let reconciled = Box::pin(postgres::reconcile((None, operator, &server), (tenancy.stored, &state), &requests, (queues, retires), prepare, pooled, settled)).await?;
        let reconciled = Reconciled { failures: reconciled.failures.into_iter().chain(closing.err()).collect(), ..reconciled };
        let divided = divided.into_inner();
        let lent = state.lent_logins(name).filter_map(|(.., login)| {
            let user = login.credential.as_ref()?.user();
            Some((user, *divided.get(user)?))
        });
        let widened = opened.settle_pools(tenancy.stored, lent, tenancy.total(divided.values())).await;
        let reconciled = Reconciled { failures: reconciled.failures.into_iter().chain(widened.err()).collect(), ..reconciled };
        let pools = match opened.pooler() {
            Pooler::Absent => PoolAccess::Direct,
            Pooler::Endpoint(Endpoint { host, port, .. }) => PoolAccess::Pooler { host: host.clone(), port: *port },
            Pooler::Logins(_) => PoolAccess::Logins(pools.into_inner()),
        };
        Ok::<_, DeploymentError>((Shared { databases: databases.into_inner(), reconciled }, pools))
    };
    let (shared, pools) = Box::pin(opened.administer(&state, bound, step, reconciling)).await?;
    step.bounded(record_pools(claim, (name, &address), &opened.held, pools, &closed)).await??;
    step.bounded(claim.record_copies(name, &shared.reconciled.copies)).await??;
    Ok(shared)
}

async fn record_pools(claim: &Claim, (instance, runtime): (&Name, &Address), server: &ObjectReference, pools: PoolAccess, closed: &BTreeSet<&str>) -> Result<(), DeploymentError> {
    let recording = claim.update(|state| {
        let users = state.services.instances.get(instance).map_or_default(|held| held.users().filter(|user| !closed.contains(user)).map(str::to_owned).collect::<BTreeSet<_>>());
        let serving = state.serving_mut(runtime, server).ok_or_else(|| refused(runtime, "is served by another server since its databases were made. Run `apply` again"))?;
        serving.details.pools = Some(pools.after(serving.details.pools.take(), |user| users.contains(user)));
        Ok::<_, DeploymentError>(())
    });
    recording.await
}

async fn draw_logins(claim: &Claim, instance: &Name, logins: &BTreeSet<String>) -> Result<(), DeploymentError> {
    let drawing = claim.update(|state| {
        let record = mem::take(&mut state.services);
        state.services = draw_credentials(record, instance, logins.iter().map(|role| (role.as_str(), CredentialKind::Login)), UnwrapErr(SysRng));
        Ok::<_, DeploymentError>(())
    });
    drawing.await
}

fn users<'user>(InstanceRecord { instance, .. }: InstanceRecord<'user>, role: &'user str) -> Vec<&'user str> {
    let issued = [&instance.credentials.logins, &instance.credentials.overlapping_logins].into_iter().filter_map(|logins| Some(logins.get(role)?.user.as_str()));
    iter::once(role).chain(issued).unique().collect()
}

fn connections(count: u64) -> Option<NonZero<u32>> { NonZero::new(u32::try_from(count).ok()?) }

pub(crate) fn unclaimed(instance: &Instance<Hosting>, state: &Snapshot) -> BTreeSet<String> {
    let Some(record) = state.services.instances.get(instance.name()) else { return BTreeSet::new() };
    let current = instance.shares.iter().flat_map(Share::logins).map(|(_, login)| login).collect::<BTreeSet<_>>();
    let recorded = match instance.category.server() {
        ServiceKind::Resource(ResourceKind::Postgres) => Either::Left(postgres::recorded_databases(record).chain(postgres::recorded_principals(record))),
        _ => Either::Right(record.ownership.iter().flat_map(|owner| owner.shares.keys()).chain(record.shares.keys()).map(String::as_str)),
    };
    recorded.filter(|name| !current.contains(*name) && !record.credentials.revoked.contains(*name)).map(str::to_owned).collect()
}

// --- [REMOVAL]

pub(crate) async fn others(address: &Address, known: &BTreeSet<&str>, operator: &Operator<'_>, state: &Snapshot, bound: NonZero<usize>) -> Result<BTreeSet<String>, DeploymentError> {
    let Some(opened) = Opened::of(operator, state, address, state.object(address)).await? else { return Ok(BTreeSet::new()) };
    opened.administer(state, bound, None, async |server, _| Ok(server.other_databases(known).await?)).await
}

pub(crate) async fn discard(instance: &Address, names: &BTreeSet<&str>, operator: &Operator<'_>, state: &Snapshot, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let address = instance.child(Segment::Runtime);
    let opened = Opened::of(operator, state, &address, state.object(&address)).await?.ok_or_else(|| refused(&address, "has no recorded server at its provider"))?;
    let stored = state.services.stored(opened.configuration.name())?;
    let (recorded, senders) = postgres::departing(stored.instance, names);
    opened.close_pools(recorded.iter().flat_map(|(_, roles)| roles.iter()).chain(senders.iter().copied())).await?;
    let departed = zirbana_postgres::ServerSpec { recorded: &recorded, recorded_logins: &senders, .. };
    Box::pin(opened.administer(state, bound, None, async |server, _| Ok(server.drop_databases(&departed).await?))).await
}
