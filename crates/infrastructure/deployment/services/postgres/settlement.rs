use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Itertools, chain};
use zirbana::reference::Address;
use zirbana_placement::services::Instance;
use zirbana_postgres::databases::{Prepared, Retirement, Subject};
use zirbana_postgres::installation::IDLE_IN_TRANSACTION;
use zirbana_postgres::maintenance::Action;
use zirbana_postgres::pgbouncer::{Pooler, PoolerLimits};
use zirbana_postgres::roles::{Client, OpenTransactions, RoleChange};
use zirbana_postgres::{PostgresError, Server};
use zirbana_state::exchange::{Effect, Task};

use super::queues::{self, exchange::MessageExchange};
use super::{Inspection, ServerRequest, maintenance, recorded_databases};
use crate::DeploymentError;
use crate::operator::{Claimed, Context};
use crate::services::hosted::Pools;
use crate::services::hosts::ShareRequest;
use crate::services::{Administration, Reconciled, answered, conclude, issue, unclaimed};
use crate::state::grants::{Backends, Credential};

// --- [TYPES] ---------------------------------------------------------------------------

struct Settlement<'run> {
    leaves_databases: bool,
    clients: Vec<Client<'run>>,
    pools: Option<Pools<'run>>,
    failures: Vec<(Subject, DeploymentError)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Claimed<'_, Context<'_>> {
    // --- [OWN_DATABASES]

    pub(crate) async fn settle_server<P>(
        &self,
        instance: &Instance<P>,
        shares: &[ShareRequest<'_>],
        exchange: &MessageExchange,
        retirement: Retirement,
        settled: Option<&dyn Fn(&Address, Result<(), DeploymentError>)>,
        lead: impl AsyncFnOnce(&Administration<'_>, PoolerLimits) -> Result<(), DeploymentError>,
    ) -> Result<Reconciled, DeploymentError> {
        let (claim, name) = (self.claim, instance.name());
        claim.update(|next| issue(next.services.instances.entry(name.clone().into()).or_default(), &instance.shares)).await?;
        let state = claim.with_current_writers().await?;
        let idle = state.is_hosted(name).then_some(IDLE_IN_TRANSACTION);
        let databases = shares.iter().filter_map(|share| share.database(&state));
        let databases = databases.update(|request| idle.into_iter().for_each(|(setting, value)| _ = request.settings.entry(setting.to_owned()).or_insert_with(|| value.to_owned())));
        let request = ServerRequest { departed: unclaimed(instance, &state), retirement, ..ServerRequest::new(state.services.stored(name)?, &state, exchange, databases) };
        let untold = shares.iter().filter_map(|request| conclude(iter::once(&request.share.owner), request.share.object(), settled, Err(request.refusal()?.clone())).err());
        let untold = untold.collect::<Vec<_>>();
        let reconciled = self.settle_databases(&request, settled, lead).await?;
        Reconciled { failures: iter::chain(untold, reconciled.failures).collect(), ..reconciled }.complete()
    }

    pub(crate) async fn settle_databases(
        &self,
        request: &ServerRequest<'_>,
        settled: Option<&dyn Fn(&Address, Result<(), DeploymentError>)>,
        lead: impl AsyncFnOnce(&Administration<'_>, PoolerLimits) -> Result<(), DeploymentError>,
    ) -> Result<Reconciled, DeploymentError> {
        let settling = async |server: &Administration<'_>| {
            let Settlement { leaves_databases, clients, failures, .. } = self.change_databases(server, request, settled, lead).await?;
            let is_lent = |subject: &Subject| matches!(subject, Subject::Role(role) if clients.iter().flat_map(Client::logins).any(|login| login.user == role));
            let (lent, own): (Vec<_>, Vec<_>) = failures.into_iter().partition(|(subject, _)| is_lent(subject));
            lent.iter().for_each(|(_, error)| tracing::warn!(instance = %request.stored.name, %error, "leaves a login of another backend as it is"));
            Ok(Reconciled { leaves_databases, failures: own.into_iter().map(|(_, failure)| failure).collect(), .. })
        };
        self.with_poolers(request, settling).await
    }

    // --- [LENT_LOGINS]

    pub(crate) async fn lend_databases(&self, request: &ServerRequest<'_>, tasks: Vec<Task<Backends>>) -> Result<Vec<Result<Task<Backends>, DeploymentError>>, DeploymentError> {
        let lending = async |server: &Administration<'_>| {
            let (ending, issuing): (Vec<_>, Vec<_>) = tasks.into_iter().partition(|task| matches!(task.effect, Effect::End));
            let ending = stream::iter(ending).then(async |task| {
                let ended = self.end_client(server, &task).await;
                answered(task, ended)
            });
            let ended = ending.collect::<Vec<_>>().await;
            let Settlement { clients, pools, failures, .. } = self.change_databases(server, request, None, async |_, _| Ok(())).await?;
            let client = |task: &Task<Backends>| clients.iter().find(|client| task.credential.as_ref().is_some_and(|credential| credential.user() == client.login.user));
            let concerns = |subject: &Subject, client: &Client<'_>| match subject {
                Subject::Pooler => true,
                Subject::Role(role) => client.logins().any(|login| [login.user, login.principal.role()].contains(&role.as_str())),
                Subject::Database(name) => client.login.database == name,
            };
            let untold = failures.iter().filter(|(subject, _)| !issuing.iter().filter_map(client).any(|client| concerns(subject, client)));
            let untold = untold.map(|(_, failure)| Err(failure.clone().at(request.address()))).collect::<Vec<_>>();
            let entering = stream::iter(issuing).map(async |mut task| {
                let entered = async {
                    let client = client(&task).ok_or_else(|| request.stored.missing(format_args!("login of `{}` to `{}`", task.consumer, task.object)))?;
                    DeploymentError::all(failures.iter().filter(|(subject, _)| concerns(subject, client)).map(|(_, failure)| failure.clone()))?;
                    for login in client.logins() {
                        server.verify_login(login.user, login.password, login.database).await?;
                    }
                    Ok::<_, DeploymentError>(OptionFuture::from(pools.as_ref().map(|pools| pools.lend(server, &client.login))).await.transpose()?.flatten())
                };
                let entered = entered.await.map(|pool| task.credential = task.credential.take().map(|credential| credential.pooled(pool)));
                answered(task, entered)
            });
            let issued = entering.buffer_unordered(server.concurrency.get()).collect::<Vec<_>>().await;
            Ok(chain!(ended, issued, untold).collect())
        };
        self.with_poolers(request, lending).await
    }

    pub(in crate::services) async fn end_client(&self, server: &Administration<'_>, task: &Task<Backends>) -> Result<(), DeploymentError> {
        let users = || task.credential.iter().flat_map(Credential::users);
        OptionFuture::from(server.hosted.map(|hosted| hosted.close_pools(users()))).await.transpose()?;
        for user in users() {
            self.claim.admit().await?;
            server.remove_login(user, OpenTransactions::End).await?;
        }
        Ok(())
    }

    // --- [CHANGES]

    async fn with_poolers<T>(&self, request: &ServerRequest<'_>, work: impl AsyncFnOnce(&Administration<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let name = request.stored.name;
        let working = async |server: Administration<'_>| {
            let mut opened = Vec::new();
            for (location, console) in self.consoles(request.state, request.stored).await {
                match console {
                    Ok(console) => opened.extend(console),
                    Err(error) => {
                        tracing::warn!(%location, instance = %name, %error, "leaves its PgBouncer to the next copy that starts there");
                        self.claim.record_pooler(name, location.clone(), None).await?;
                    }
                }
            }
            let poolers = opened.iter().map(|console| console.pooler(name)).collect::<Vec<_>>();
            work(&Administration { server: Server { poolers: &poolers, ..server.server }, ..server }).await
        };
        Box::pin(self.administer(self.claim.into(), name, working)).await
    }

    async fn change_databases<'run>(
        &self,
        server: &Administration<'run>,
        request: &'run ServerRequest<'run>,
        settled: Option<&dyn Fn(&Address, Result<(), DeploymentError>)>,
        lead: impl AsyncFnOnce(&Administration<'_>, PoolerLimits) -> Result<(), DeploymentError>,
    ) -> Result<Settlement<'run>, DeploymentError> {
        let (stored, is_due) = (request.stored, request.retirement == Retirement::Due);
        server.hosted.map_or(Ok(()), |hosted| hosted.configuration.require_version(&request.address(), &hosted.server))?;

        // --- [PLAN]

        let Inspection { spec, observed, work, unreviewed } = request.inspect(server).await?;
        let plan = server.propose(&spec, observed).await;
        let unreviewed = unreviewed.into_iter().filter(|(database, _)| plan.databases.contains_key(*database)).collect::<BTreeMap<_, _>>();
        let plan = plan.without(|database| unreviewed.contains_key(database));
        let sharing = request.selected().into_group_map_by(|request| request.share.object());
        let owners = |database: &str| sharing.get(database).into_iter().flatten().map(|request| &request.share.owner);

        // --- [POOLS]

        let leaving = request.departed.iter().filter(|_| is_due).flat_map(|role| stored.instance.users(role)).collect::<BTreeSet<_>>();
        let staying = recorded_databases(stored.instance).filter(|database| !is_due && request.departed.contains(*database));
        let pools = server.hosted.map(|hosted| Pools::new(hosted, request, &plan.limits));
        let unclosed = OptionFuture::from(pools.as_ref().map(|pools| pools.close(self.claim, &leaving))).await.and_then(Result::err);
        let pools = OptionFuture::from(pools.map(|pools| pools.divide(staying))).await.transpose()?;

        // --- [CHANGES]

        self.intend_seeds(&plan.created().flat_map(owners).collect()).await?;
        let waiting = Mutex::new(Vec::new());
        let is_known = |database: &str| {
            let roles = sharing.get(database).into_iter().flatten().flat_map(|request| request.roles.iter()).filter_map(|role| plan.roles.get(role));
            let keeps_logins = roles.flat_map(|role| &role.changes).all(|change| matches!(change, RoleChange::LimitConnections(_)));
            stored.instance.poolers.is_empty() || keeps_logins && stored.instance.poolers.len() == server.poolers.len()
        };
        let settling = async |database: &str, prepared: Result<Prepared<'_>, PostgresError>| {
            let (prepared, requests) = (prepared?, sharing.get(database).into_iter().flatten());
            OptionFuture::from(work.get(database).map(|queued| queues::apply(server, database, queued, request.state.runs_queue_schedules()))).await.transpose()?;
            let observer = owners(database).next().map(|owner| self.run.schema_observer(owner));
            prepared.change_schema(&|progress| observer.iter().for_each(|observe| observe(progress))).await?;
            let is_settled = plan.databases.get(database).is_some_and(|planned| planned.schema.is_some());
            let mut owned = requests.clone().filter(|request| !request.share.is_read() && !is_settled);
            let partitioned = owned.find_map(|request| request.share.structure()).filter(|structure| !structure.partitions.is_empty());
            OptionFuture::from(partitioned.map(|structure| maintenance::advance(server, database, structure, async |step, _| step.action == Action::Create))).await.transpose()?;
            for (pools, request) in pools.iter().cartesian_product(requests) {
                pools.open(self.claim, server, request).await?;
            }
            if is_known(database) {
                return conclude(owners(database), database, settled, Ok(()));
            }
            waiting.lock().push(database.to_owned());
            Ok(())
        };
        self.claim.admit().await?;
        let failures = Box::pin(server.apply_with(&plan, settling)).await;
        let leading = async {
            let copies =
                request.databases.iter().filter_map(|request| Some((request.share.owner.clone(), usize::try_from(*plan.limits.copies.get(request.roles.writer.as_str())?).unwrap_or(usize::MAX))));
            self.claim.record_copies(stored.name, &copies.collect()).await?;
            let held = OptionFuture::from(server.poolers.first().filter(|_| !is_due).map(Pooler::observe)).await.transpose()?.map_or_default(|held| held.limits.users);
            let PoolerLimits { clients, users } = plan.limits.pooler(|_| true);
            lead(server, PoolerLimits { clients, users: held.into_iter().chain(users).collect() }).await
        };
        let led = Box::pin(leading).await.err();
        let unsettled = OptionFuture::from(pools.as_ref().map(Pools::settle)).await.and_then(Result::err);

        // --- [ANSWERS]

        let unpooled = chain!(unclosed, led, unsettled).map(|failure| (Subject::Pooler, failure));
        let failures = chain!(request.refused(plan.refused, unreviewed), failures, unpooled).collect::<Vec<_>>();
        if failures.iter().all(|(subject, _)| *subject != Subject::Pooler) {
            waiting.into_inner().iter().for_each(|database| drop(conclude(owners(database), database, settled, Ok(()))));
        }
        let untold = failures.into_iter().filter_map(|(subject, failure)| {
            let untold = if let Subject::Database(database) = &subject { conclude(owners(database), database, settled, Err(failure)) } else { Err(failure) };
            Some((subject, untold.err()?))
        });
        Ok(Settlement { leaves_databases: plan.defers, clients: spec.clients.clone(), pools, failures: untold.collect() })
    }
}
