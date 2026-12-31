use core::{future::ready, iter, slice};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{LocalBoxFuture, OptionFuture, join_all};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_machine::files::Content;

use crate::collections::grouped;
use crate::errors::ServiceError;
use crate::journal::{Attempt, Failure, Invocation, Journal, Stage};
use crate::manager::{ServiceGroup, ServiceManager};
use crate::plan::{Action, Change, Plan, Process, Transition};
use crate::readiness::{is_ready, wait_until_ready_or_exit};
use crate::service::{Service, ServiceId};
use crate::status::ServiceStatus;
use crate::supervision::Scope;
use crate::supervisor::{Control, Supervisor};

// --- [TYPES] ---------------------------------------------------------------------------

struct Transaction<'run> {
    group: ServiceGroup<'run>,
    supervisors: BTreeMap<Scope, Option<Box<dyn Supervisor + 'run>>>,
}

impl<'run> Transaction<'run> {
    async fn open(group: ServiceGroup<'run>, scopes: &BTreeSet<Scope>) -> Result<Self, ServiceError> {
        let manager = group.manager;
        let connecting = scopes.iter().map(async |&scope| manager.connect(scope, scope.into(), None).await.map(|supervisor| (scope, supervisor)));
        Ok(Self { group, supervisors: join_all(connecting).await.into_iter().collect::<Result<_, _>>()? })
    }

    fn supervisor(&self, scope: Scope) -> Option<&dyn Supervisor> { self.supervisors.get(&scope).and_then(Option::as_deref) }

    async fn status(&self, id: &ServiceId) -> Result<Option<ServiceStatus>, ServiceError> {
        OptionFuture::from(self.supervisor(id.scope).map(|supervisor| supervisor.observe(&id.name))).await.transpose()
    }

    // --- [STEPS]

    async fn each(&self, attempts: Vec<Result<Attempt, Failure>>, work: impl AsyncFn(&Attempt) -> Result<(), ServiceError>) -> Vec<Result<Attempt, Failure>> {
        let working = stream::iter(attempts).map(async |attempt| {
            let attempt = attempt?;
            let outcome = work(&attempt).await;
            outcome.map_err(|error| Failure { service: attempt.id.clone(), error }).map(|()| attempt)
        });
        working.buffered(self.group.bound.get()).collect().await
    }

    async fn together(&self, attempts: Vec<Result<Attempt, Failure>>, work: impl AsyncFn(Scope, &[Attempt]) -> Result<(), ServiceError>) -> Vec<Result<Attempt, Failure>> {
        let (attempts, failures): (Vec<_>, Vec<_>) = attempts.into_iter().partition_result();
        let scopes = grouped::<_, _, Vec<_>>(attempts.into_iter().map(|attempt| (attempt.id.scope, [attempt])));
        let working = stream::iter(scopes.into_iter().rev()).then(async |(scope, attempts)| {
            let outcome = work(scope, &attempts).await;
            match outcome {
                Ok(()) => attempts.into_iter().map(Ok).collect(),
                Err(error) if attempts.len() > 1 && !error.is_connection_lost() => {
                    let alone = attempts.into_iter().map(Ok).collect();
                    self.each(alone, async |attempt| work(scope, slice::from_ref(attempt)).await).await
                }
                Err(error) => iter::zip(attempts, [error]).map(|(attempt, error)| Err(Failure { service: attempt.id, error })).collect::<Vec<_>>(),
            }
        });
        working.concat().await.into_iter().chain(failures.into_iter().map(Err)).collect()
    }

    // --- [EXCHANGE]

    async fn replace(&self, attempts: Vec<Result<Attempt, Failure>>, planned: &BTreeSet<ServiceId>) -> Vec<Result<Attempt, Failure>> {
        let manager = self.group.manager;
        let ended = self.each(attempts, async |attempt| match (self.supervisor(attempt.id.scope), attempt.transition.ending) {
            (Some(supervisor), Some(ending)) => supervisor.end(&attempt.id.name, ending).await.map(drop),
            (None, _) | (_, None) => Ok(()),
        });
        let replacing = self.together(ended.await, async |scope, attempts| {
            let journals = attempts.iter().map(|attempt| manager.journaled(attempt, Stage::Replacing)).collect::<Result<Vec<_>, _>>()?;
            let own = journals.into_iter().chain(attempts.iter().flat_map(|attempt| attempt.own.clone()));
            manager.place_files(scope, own, planned, &attempts.iter().map(|attempt| (&attempt.id, &attempt.files)).collect()).await?;
            OptionFuture::from(self.supervisor(scope).map(Supervisor::reload_units)).await.unwrap_or(Ok(()))
        });
        replacing.await
    }

    async fn proceed(&self, attempts: Vec<Result<Attempt, Failure>>) -> Vec<Result<Attempt, Failure>> {
        let manager = self.group.manager;
        let reloaded = self.each(attempts, async |attempt| match (self.supervisor(attempt.id.scope), &attempt.transition.process) {
            (Some(supervisor), Process::Reload { by: Some(by), within }) => supervisor.reload(&attempt.id.name, by, *within).await,
            (None, _) | (_, Process::Keep | Process::Start | Process::Restart | Process::Reload { by: None, .. }) => Ok(()),
        });
        let placed = self.together(reloaded.await, async |scope, attempts| {
            let placing = attempts.iter().map(async |attempt| {
                let invocation = Invocation::from(&self.status(&attempt.id).await?.unwrap_or_default());
                let after = Some(invocation).filter(|former| attempt.transition.process == Process::Restart || !former.is_active);
                manager.journaled(attempt, Stage::Placed { after })
            });
            manager.write(scope, join_all(placing).await.into_iter().collect::<Result<Vec<_>, _>>()?).await
        });
        self.each(placed.await, async |attempt| self.launch(attempt).await).await
    }

    async fn launch(&self, attempt: &Attempt) -> Result<(), ServiceError> {
        let (manager, ServiceId { name, scope }) = (self.group.manager, &attempt.id);
        let Transition { process, readiness, .. } = &attempt.transition;
        let Some(supervisor) = self.supervisor(*scope) else {
            tracing::warn!(service = name, reason = %manager.offline(*scope), "changed on disk alone");
            return Ok(());
        };
        match process {
            Process::Keep | Process::Reload { .. } => (),
            Process::Start => supervisor.control(name, Control::Resume).await?,
            Process::Restart => supervisor.relaunch(name).await?,
        }
        let waiting = readiness.as_ref().map(|readiness| wait_until_ready_or_exit(supervisor.ended(name), &manager.machine, *scope, name, readiness));
        OptionFuture::from(waiting).await.transpose()?;
        let Process::Reload { .. } = process else { return Ok(()) };
        let status = supervisor.observe(name).await?;
        (Invocation::from(&status) == attempt.former).ok_or_else(|| ServiceError::ReloadEnded { service: name.clone(), process: status.process })
    }

    // --- [CHANGES]

    async fn change(&self, plan: &Plan, stage: &[Change], blocked: &BTreeSet<String>) -> Vec<Failure> {
        let manager = self.group.manager;
        let planned = plan.effective().filter(|id| !blocked.contains(&id.name)).cloned().collect::<BTreeSet<_>>();
        let beginning = stage.iter().filter(|change| !blocked.contains(&change.service.name)).map(async |change| {
            let begun = self.begin(change, &planned, blocked).await;
            begun.map_err(|error| Failure { service: change.service.clone(), error }).transpose()
        });
        let begun = stream::iter(beginning).buffered(self.group.bound.get()).filter_map(ready).collect::<Vec<_>>().await;
        let recorded = self.together(begun, async |scope, attempts| manager.record(scope, attempts).await).await;
        let halted = recorded.iter().filter_map(|attempt| Some(attempt.as_ref().err()?.service.name.clone())).collect::<BTreeSet<_>>();
        let whole = recorded.into_iter().filter(|attempt| attempt.as_ref().ok().is_none_or(|attempt| !halted.contains(&attempt.id.name)));
        let changed = self.proceed(self.replace(whole.collect(), &planned).await).await;

        let (changed, failures): (Vec<_>, Vec<_>) = changed.into_iter().partition_result();
        if is_disconnected(&failures) {
            return failures;
        }
        let failed = failures.iter().map(|failure| failure.service.name.as_str()).collect::<BTreeSet<_>>();
        let forgotten = manager.forget(changed.iter().map(|attempt| &attempt.id).filter(|id| !failed.contains(id.name.as_str()))).await;
        let scopes = stage.iter().map(|change| &change.service).filter(|id| failed.contains(id.name.as_str())).map(|id| id.scope).collect();
        let undone = match self.group.journals(&scopes).await {
            Ok(journals) => self.undo(journals.into_iter().filter(|(id, _)| failed.contains(id.name.as_str())).collect()).await,
            Err(error) => iter::zip(&failures, [error]).map(|(failure, error)| Failure { service: failure.service.clone(), error }).collect(),
        };
        failures.into_iter().chain(forgotten).chain(undone).collect()
    }

    async fn begin(&self, Change { service: id, after, action, .. }: &Change, planned: &BTreeSet<ServiceId>, blocked: &BTreeSet<String>) -> Result<Option<Attempt>, ServiceError> {
        let manager = self.group.manager;
        let failed = NEVec::try_from_vec(after.intersection(blocked).cloned().collect());
        failed.map_or(Ok(()), |dependencies| Err(ServiceError::FailedDependencies { service: id.name.clone(), dependencies }))?;
        let overridden = |paths| ServiceError::Overridden { service: id.clone(), paths };
        let exchange = match action {
            Action::Unchanged => return Ok(None),
            Action::Overridden(paths) => return Err(overridden(paths.clone())),
            Action::Update(exchange) | Action::Remove(exchange) => exchange,
        };
        let status = self.status(id).await?.unwrap_or_default();
        manager.overrides(id, Some(&status), &BTreeMap::new()).map_or(Ok(()), |paths| Err(overridden(paths)))?;
        let process = match &exchange.transition.process {
            Process::Reload { .. } if status.process.pid().is_none() => Process::Restart,
            planned => planned.clone(),
        };
        let is_left = id.scope == Scope::User && process == Process::Keep;
        (self.supervisor(id.scope).is_some() || is_left).ok_or_else(|| manager.offline(id.scope))?;
        let files = exchange.files.iter().map(|(path, change)| (path.clone(), change.content.clone())).collect::<BTreeMap<_, _>>();
        let is_released = matches!(action, Action::Update(_)) && id.scope == Scope::User && planned.contains(&ServiceId::new(id.name.clone(), Scope::System));
        let saved = files.iter().filter(|(_, content)| !is_released || **content == Content::Absent).map(|(path, _)| path.clone()).collect();
        let transition = Transition { process, ..exchange.transition.clone() };
        Ok(Some(Attempt { id: id.clone(), former: Invocation::from(&status), transition, own: exchange.units.clone(), files, saved }))
    }

    // --- [RECOVERY]

    async fn is_complete(&self, id: &ServiceId, journal: &Journal) -> Result<bool, ServiceError> {
        let is_reached = journal.is_reached(&self.status(id).await?.unwrap_or_default());
        match journal.transition.readiness.as_ref().filter(|_| is_reached) {
            Some(readiness) => is_ready(&self.group.manager.machine, id.scope, &id.name, readiness).await,
            None => Ok(is_reached),
        }
    }

    async fn undo(&self, journals: BTreeMap<ServiceId, Result<Journal, ServiceError>>) -> Vec<Failure> {
        let manager = self.group.manager;
        let reading = journals.into_iter().map(async |(id, journal)| {
            let undoing = async { Ok::<_, ServiceError>(manager.reversal(id.clone(), journal?, self.status(&id).await?.as_ref())) };
            undoing.await.map_err(|error| Failure { service: id.clone(), error })
        });
        let begun = stream::iter(reading).buffered(self.group.bound.get()).collect::<Vec<_>>().await;
        let (replaced, failures): (Vec<_>, Vec<_>) = self.replace(begun, &BTreeSet::new()).await.into_iter().partition_result();
        let ids = replaced.iter().map(|attempt| attempt.id.clone()).collect::<Vec<_>>();
        let returned = self.proceed(replaced.into_iter().map(Ok).collect()).await.into_iter().filter_map(Result::err);
        let returned = returned.map(|Failure { service, error }| {
            let error = ServiceError::NotRestored { service: service.clone(), source: error.into() };
            Failure { service, error }
        });
        let failures = failures.into_iter().chain(returned).collect::<Vec<_>>();
        let forgotten = if is_disconnected(&failures) { Vec::new() } else { manager.forget(&ids).await };
        failures.into_iter().chain(forgotten).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub async fn install(&self, service: &Service) -> Result<(), NEVec<ServiceError>> { self.group(&service.id.name).reconcile(slice::from_ref(service)).await }

    pub async fn uninstall(&self, name: &str) -> Result<(), NEVec<ServiceError>> { self.group(name).reconcile(&[]).await }
}

impl ServiceGroup<'_> {
    pub async fn reconcile(&self, services: &[Service]) -> Result<(), NEVec<ServiceError>> {
        match self.apply(services).await {
            Err(mut errors) if errors.iter().any(ServiceError::is_connection_lost) => {
                let recovering = async {
                    let manager = ServiceManager { machine: self.manager.machine.reconnect().await.map_err(ServiceError::from)?, ..self.manager.clone() };
                    ServiceGroup { manager: &manager, ..*self }.recover().await
                };
                errors.extend(recovering.await.err().into_iter().flatten());
                Err(errors)
            }
            applied => applied,
        }
    }

    // --- [RECOVERY]

    async fn unfinished_scopes(&self) -> Result<BTreeSet<Scope>, ServiceError> { Ok(self.journals(&Scope::ALL.into()).await?.into_keys().map(|id| id.scope).collect()) }

    pub async fn recover(&self) -> Result<(), NEVec<ServiceError>> {
        let scopes = self.unfinished_scopes().await?;
        self.while_locked(&scopes, async { raised(self.resume(&scopes).await?) }.boxed_local()).await
    }

    async fn resume(&self, scopes: &BTreeSet<Scope>) -> Result<Vec<Failure>, ServiceError> {
        let journals = self.journals(scopes).await?;
        let transaction = Transaction::open(*self, &journals.keys().map(|id| id.scope).collect()).await?;
        let judging = journals.iter().map(async |(id, journal)| {
            let is_complete = match journal {
                Ok(journal) => transaction.is_complete(id, journal).await?,
                Err(_) => false,
            };
            Ok::<_, ServiceError>((!is_complete).then(|| id.name.clone()))
        });
        let unfinished = stream::iter(judging).buffer_unordered(self.bound.get()).filter_map(async |judged| judged.transpose()).try_collect::<BTreeSet<_>>().await?;
        let (open, complete) = journals.into_iter().partition::<BTreeMap<_, _>, _>(|(id, _)| unfinished.contains(&id.name));
        let forgotten = self.manager.forget(complete.keys()).await;
        Ok(iter::chain(forgotten, transaction.undo(open).await).collect())
    }

    // --- [APPLICATION]

    async fn apply(&self, services: &[Service]) -> Result<(), NEVec<ServiceError>> {
        let mut scopes = match self.unfinished_scopes().await? {
            finished if finished.is_empty() => Some(self.plan(services).await?).filter(|plan| !plan.is_empty()).map(|plan| plan.scopes()),
            unfinished => Some(unfinished),
        };
        while let Some(locked) = scopes {
            scopes = self.while_locked(&locked, self.converge(services, &locked).boxed_local()).await?;
        }
        Ok(())
    }

    async fn converge(&self, services: &[Service], scopes: &BTreeSet<Scope>) -> Result<Option<BTreeSet<Scope>>, NEVec<ServiceError>> {
        let recovered = self.resume(scopes).await?;
        let plan = self.plan(services).await?;
        let needed = &plan.scopes() | scopes;
        if needed != *scopes {
            return Ok(Some(needed));
        }
        let transaction = Transaction::open(*self, scopes).await?;
        let unfinished = plan.interrupted().map(|id| id.name.clone()).collect::<BTreeSet<_>>();
        let is_superseded = |name: &str| !unfinished.contains(name) && plan.effective().any(|id| id.name == name);
        let left = recovered.into_iter().filter(|failure| !is_superseded(&failure.service.name)).collect::<Vec<_>>();
        let applying = stream::iter(plan.stages()).map(Ok).try_fold(left, async |failures, stage| {
            let blocked = &unfinished | &failures.iter().map(|failure| failure.service.name.clone()).collect::<BTreeSet<_>>();
            let stage_failures = transaction.change(&plan, stage, &blocked).await;
            let is_ended = is_disconnected(&stage_failures);
            let failures = failures.into_iter().chain(stage_failures).collect::<Vec<_>>();
            if is_ended { Err(failures) } else { Ok(failures) }
        });
        raised(applying.await.unwrap_or_else(|failures| failures)).map(|()| None)
    }

    async fn while_locked<T: 'static>(&self, scopes: &BTreeSet<Scope>, work: LocalBoxFuture<'_, Result<T, NEVec<ServiceError>>>) -> Result<T, NEVec<ServiceError>> {
        let locks = scopes.iter().map(|&scope| (scope, self.manager.state_path(&ServiceId::new(self.prefix.to_owned(), scope), "lock"))).collect();
        self.manager.while_locked(locks, work).await
    }
}

fn is_disconnected(failures: &[Failure]) -> bool { failures.iter().any(|failure| failure.error.is_connection_lost()) }

fn raised(failures: Vec<Failure>) -> Result<(), NEVec<ServiceError>> { NEVec::try_from_vec(failures.into_iter().map(|failure| failure.error).collect()).map_or(Ok(()), Err) }
