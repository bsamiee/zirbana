use core::{iter, mem, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::reference::{Address, Segment};
use zirbana_accounts::ObjectReference;
use zirbana_managed_databases::pools::Pooler;
use zirbana_managed_databases::servers::{Endpoint, Route};
use zirbana_placement::services::{Hosting, Instance, Share};
use zirbana_postgres::installation::IDLE_IN_TRANSACTION;
use zirbana_provisioning::execution::Step;

use super::planning::Change;
use super::sessions::{connections, users};
use crate::DeploymentError;
use crate::errors::{refused, unsupported_by};
use crate::operator::{Claimed, Operator};
use crate::services::postgres::queues::{self, exchange::MessageExchange};
use crate::services::postgres::{self, DatabaseRequest, ServerRequest};
use crate::services::{Administration, Reconciled, with_logins};
use crate::state::work::Infrastructure;
use crate::state::work::servers::PoolAccess;
use crate::state::{Identities, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SHARES]

impl Claimed<'_> {
    pub(crate) async fn share_hosted_server(
        &self,
        change: &Change,
        instance: &Instance<Hosting>,
        exchange: &MessageExchange,
        is_included: impl Fn(&Address) -> bool,
        settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>,
        step: &Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Reconciled, DeploymentError> {
        let (claim, name, address, retires) = (self.claim, instance.name(), instance.address().child(Segment::Runtime), settled.is_none());
        let recorded = Identities::of(&claim.state(), step).object(&address).cloned();
        let reference = recorded.or_else(|| change.object.clone()).ok_or_else(|| refused(&address, "has no recorded native identity"))?;
        let hosted = step.bounded(change.configuration.open(self, &reference)).await??.ok_or_else(|| refused(&address, "is gone at its supplier"))?;
        change.configuration.require_version(&address, &hosted.server)?;
        let drawing = claim.update(|next| {
            next.services = with_logins(mem::take(&mut next.services), name, &instance.shares);
            Ok::<_, DeploymentError>(())
        });
        step.bounded(drawing).await??;

        // --- [REQUESTS]

        let state = claim.state();
        let stored = state.services.stored(name)?;
        let requests = instance.shares.iter().filter_map(|share| Some(DatabaseRequest { is_selected: is_included(&share.owner), ..DatabaseRequest::new(share, &state)? }));
        let requests = requests.update(|desired| _ = desired.settings.entry(IDLE_IN_TRANSACTION.0.to_owned()).or_insert_with(|| IDLE_IN_TRANSACTION.1.to_owned()));
        let request = ServerRequest::new(stored, &state, exchange, requests);
        let unclaimed = unclaimed(instance, &state);
        let departed = postgres::recorded_databases(stored.instance).filter(|database| !retires && unclaimed.contains(*database)).collect::<Vec<_>>();
        let closed = unclaimed.iter().filter(|_| retires).flat_map(|role| users(stored, role)).collect::<BTreeSet<_>>();
        let lent = || state.lent_logins(name).filter_map(|(.., login)| Some(login.credential.as_ref()?.user()));
        let senders = instance.shares.iter().flat_map(queues::producers).count() as u64;

        // --- [CONTENTS]

        let (pools, told, sizes) = (Mutex::new(BTreeMap::new()), Mutex::new(Vec::new()), Mutex::new(BTreeMap::<String, u64>::new()));
        let reconciling = async |server: Administration<'_>| {
            let allot = async |divided: &BTreeMap<&str, u64>| {
                let total = divided.values().sum::<u64>() + senders;
                let staying = request.databases.iter().filter(|request| request.is_selected).map(|request| request.roles.writer.as_str()).unique().chain(lent());
                let staying = staying.filter_map(|role| Some((role, *divided.get(role)?)));
                let allotted = hosted.divide_pools(stored, staying.chain(departed.iter().map(|role| (*role, total))), total).await?;
                sizes.lock().extend(divided.iter().map(|(login, size)| ((*login).to_owned(), *size)));
                Ok::<_, DeploymentError>(allotted.into_iter().map(|(role, size)| (role.to_owned(), NonZero::<u64>::from(size).get())).collect())
            };
            let opened = async |request: &DatabaseRequest<'_>, size: Option<u64>| {
                let size = size.and_then(connections).ok_or_else(|| unsupported_by(name, "invalid pool size"))?;
                let (database, writer) = (request.share.object(), request.roles.writer.as_str());
                let earlier = request.recorded.filter(|earlier| earlier.native_name == writer).map(|earlier| earlier.object());
                let producers = queues::producers(request.share).map(|sender| (sender.role.as_str(), NonZero::<u32>::MIN));
                for (role, size) in iter::chain([(writer, size)], producers) {
                    let former = stored.instance.credentials.overlapping_logins.get(role).map_or(role, |login| login.user.as_str());
                    let login @ (user, _) = stored.login(role)?;
                    let pool = hosted.pool(&server, (database, earlier), (login, former), size).await?;
                    pools.lock().extend(pool.map(|pool| (user.to_owned(), pool)));
                }
                Ok(())
            };
            let tell = |database: &Address, result: Result<(), DeploymentError>| told.lock().push((database.clone(), result));
            let closing = OptionFuture::from(retires.then(|| hosted.close_pools(&closed))).await.and_then(Result::err);
            let reconciled = Box::pin(self.context().reconcile_databases(&server, &request, retires, allot, opened, (!retires).then_some(&tell))).await?;
            let sizes = mem::take(&mut *sizes.lock());
            let widened = hosted.settle_pools(stored, lent().filter_map(|user| Some((user, *sizes.get(user)?))), sizes.values().sum::<u64>() + senders).await.err();
            Ok(Reconciled { failures: reconciled.failures.into_iter().chain(closing).chain(widened).collect(), ..reconciled })
        };
        let reconciled = Box::pin(hosted.administer(&state, Some(step), reconciling)).await?;

        // --- [RECORDS]

        let made = match hosted.pooler(Route::Public) {
            Pooler::Absent => PoolAccess::Direct,
            Pooler::Endpoint(Endpoint { host, port, .. }) => PoolAccess::Pooler { host: host.clone(), port: *port },
            Pooler::Logins(_) => PoolAccess::Logins(pools.into_inner()),
        };
        let recording = claim.update(|next| {
            let users = next.services.instances.get(name).map_or_default(|held| held.users().filter(|user| !closed.contains(user)).map(str::to_owned).collect::<BTreeSet<_>>());
            let serving = next.serving_mut(&address, &reference).ok_or_else(|| refused(&address, "is served by another server since its databases were made. Run `apply` again"))?;
            serving.details.pools = Some(made.after(serving.details.pools.take(), |user| users.contains(user)));
            Ok::<_, DeploymentError>(())
        });
        step.bounded(recording).await??;
        settled.into_iter().for_each(|settled| mem::take(&mut *told.lock()).into_iter().for_each(|(database, result)| settled(&database, result)));
        reconciled.complete()
    }
}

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

impl Operator<'_> {
    pub(crate) async fn other_hosted_databases(&self, runtime: &Address, reference: Option<&ObjectReference>, known: &BTreeSet<&str>, state: &Snapshot) -> Result<BTreeSet<String>, DeploymentError> {
        match self.find_hosted_client(state, runtime, reference).await? {
            Some(hosted) => hosted.administer(state, None, async |server| Ok(server.other_databases(known).await?)).await,
            None => Ok(BTreeSet::new()),
        }
    }

    pub(crate) async fn discard_hosted_databases(&self, instance: &Address, names: &BTreeSet<&str>, state: &Snapshot) -> Result<(), DeploymentError> {
        let hosted = self.hosted_client(state, &instance.child(Segment::Runtime)).await?;
        let (recorded, senders) = postgres::departing(state.services.stored(hosted.configuration.name())?.instance, names);
        hosted.close_pools(recorded.iter().flat_map(|(_, roles)| roles.iter()).chain(senders.iter().copied())).await?;
        let departed = zirbana_postgres::ServerSpec { recorded: &recorded, recorded_logins: senders, .. };
        Box::pin(hosted.administer(state, None, async |server| Ok(server.drop_databases(&departed).await?))).await
    }
}
