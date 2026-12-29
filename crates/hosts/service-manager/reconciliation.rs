use core::{iter, num::NonZero, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, path::PathBuf};

use futures::future::{LocalBoxFuture, join_all};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana_machine::files::{Content, Entry, Placement};

use crate::errors::ServiceError;
use crate::manager::{ServiceManager, Supervisor};
use crate::plan::{Action, Change, Plan};
use crate::readiness::{is_ready, wait_until_ready_or_exit};
use crate::service::{FileKind, Readiness, Service, ServiceId, grouped};
use crate::status::{ActiveState, ServiceStatus};
use crate::supervision::{Manager, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Serialize)]
struct Journal {
    id: ServiceId,
    active: bool,
    paths: Vec<PathBuf>,
}

#[derive(Debug, Deserialize, Serialize)]
enum Step {
    Recorded,
    Placed,
    Starting { former: Option<Timestamp>, readiness: Option<Box<Readiness>> },
}

struct Transaction<'manager> {
    manager: &'manager ServiceManager,
    supervisors: BTreeMap<Scope, Option<Box<dyn Supervisor + 'manager>>>,
    bound: NonZero<usize>,
    live: Vec<Journal>,
    reached: BTreeSet<ServiceId>,
    failed: BTreeSet<String>,
    errors: Vec<ServiceError>,
}

impl<'manager> Transaction<'manager> {
    async fn open(manager: &'manager ServiceManager, scopes: &BTreeSet<Scope>, bound: NonZero<usize>) -> Result<Self, ServiceError> {
        let connecting = scopes.iter().map(async |&scope| manager.connect(scope, scope.into(), None).await.map(|supervisor| (scope, supervisor)));
        let supervisors = join_all(connecting).await.into_iter().collect::<Result<_, _>>()?;
        Ok(Self { manager, supervisors, bound, live: Vec::new(), reached: BTreeSet::new(), failed: BTreeSet::new(), errors: Vec::new() })
    }

    async fn resume(
        manager: &'manager ServiceManager,
        owner: &str,
        scopes: &BTreeSet<Scope>,
        bound: NonZero<usize>,
        is_selected: impl Fn(&ServiceId) -> bool,
    ) -> Result<(Self, BTreeSet<ServiceId>), NEVec<ServiceError>> {
        let all = Scope::ALL.into();
        let (held, transaction) = tokio::join!(manager.journals(owner, &all, is_selected), Self::open(manager, scopes, bound));
        let (held, transaction) = (held?, transaction?);
        let unlocked = held.keys().filter(|id| !scopes.contains(&id.scope)).map(|id| ServiceError::Interrupted { service: id.clone() });
        NEVec::try_from_vec(unlocked.collect()).map_or(Ok(()), Err)?;
        let judging = held.iter().map(async |(id, bytes)| {
            let committed = match manager.decode_journal(id, bytes) {
                Ok((_, step)) => transaction.is_committed(id, &step).await?,
                Err(_) => false,
            };
            Ok::<_, ServiceError>((!committed).then(|| id.name.clone()))
        });
        let unfinished = stream::iter(judging).buffer_unordered(bound.get()).filter_map(async |result| result.transpose()).try_collect::<BTreeSet<_>>().await?;
        let (open, committed) = held.into_keys().partition::<BTreeSet<_>, _>(|id| unfinished.contains(&id.name));
        NEVec::try_from_vec(manager.forget_journals(&committed).await).map_or(Ok((transaction, open)), Err)
    }

    async fn is_committed(&self, id: &ServiceId, step: &Step) -> Result<bool, ServiceError> {
        match (step, self.supervisor(id.scope)) {
            (Step::Placed, _) => Ok(true),
            (Step::Recorded, _) | (Step::Starting { .. }, None) => Ok(false),
            (Step::Starting { former, readiness }, Some(supervisor)) => {
                let status = supervisor.status(&id.name).await?;
                let is_running = status.finished || status.is_active() && status.active != Some(ActiveState::Activating);
                match readiness {
                    _ if !is_running || status.since.is_some() && status.since == *former => Ok(false),
                    Some(readiness) => is_ready(&self.manager.machine, id.scope, &id.name, readiness).await,
                    None => Ok(true),
                }
            }
        }
    }

    fn supervisor(&self, scope: Scope) -> Option<&dyn Supervisor> { self.supervisors.get(&scope).and_then(Option::as_deref) }

    fn ids(&self) -> BTreeSet<ServiceId> { self.live.iter().map(|unit| unit.id.clone()).collect() }

    fn fail(&mut self, failures: impl IntoIterator<Item = (Vec<String>, ServiceError)>) {
        for (names, error) in failures {
            self.failed.extend(names);
            self.errors.push(error);
        }
        self.live.retain(|unit| !self.failed.contains(&unit.id.name));
    }

    async fn status(&self, id: &ServiceId) -> Result<ServiceStatus, ServiceError> {
        match self.supervisor(id.scope) {
            Some(supervisor) => supervisor.status(&id.name).await,
            None => Ok(ServiceStatus::default()),
        }
    }

    async fn observe(&mut self, changes: impl IntoIterator<Item = &Change>) {
        let observing = changes.into_iter().map(async |Change { service: id, action, .. }| {
            (self.supervisor(id.scope).is_some() || !matches!(action, Action::Start(_) | Action::Restart(_))).ok_or_else(|| (vec![id.name.clone()], self.manager.offline(id.scope)))?;
            let status = self.status(id).await.map_err(|error| (vec![id.name.clone()], error))?;
            let owned = self.manager.owned_paths(id);
            match ServiceManager::overrides(&owned, Some(&status), &BTreeMap::new()) {
                Some(paths) => Err((vec![id.name.clone()], ServiceError::Overridden { service: id.clone(), paths })),
                None => Ok(Journal { id: id.clone(), active: status.is_active(), paths: owned.into_keys().collect() }),
            }
        });
        let (live, failures): (Vec<_>, Vec<_>) = stream::iter(observing).buffered(self.bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        self.live = live;
        self.fail(failures);
    }

    async fn each(&mut self, work: impl AsyncFn(&Journal, Option<&dyn Supervisor>) -> Result<(), ServiceError>) {
        let outcomes = stream::iter(&self.live).map(async |unit| work(unit, self.supervisor(unit.id.scope)).await.map_err(|error| (vec![unit.id.name.clone()], error)));
        let failures = outcomes.buffer_unordered(self.bound.get()).filter_map(async |outcome| outcome.err()).collect::<Vec<_>>().await;
        self.fail(failures);
    }

    async fn place(&mut self, placements: impl Fn(&Journal) -> Result<Vec<Placement>, ServiceError>) {
        let attempt = async |scope: Scope, units: &[&Journal]| {
            let wanted = units.iter().map(|unit| placements(unit)).flatten_ok().collect::<Result<Vec<_>, _>>()?;
            self.manager.machine.place(wanted, scope.into()).await.map_err(ServiceError::from)
        };
        let scopes = grouped::<_, _, Vec<_>>(self.live.iter().map(|unit| (unit.id.scope, [unit])));
        let placing = scopes.into_iter().map(async |(scope, units)| match attempt(scope, &units).await {
            Ok(()) => Vec::new(),
            Err(error) if units.len() == 1 || error.is_connection_lost() => vec![(units.iter().map(|unit| unit.id.name.clone()).collect(), error)],
            Err(_) => {
                let alone = stream::iter(&units).map(async |unit| attempt(scope, slice::from_ref(unit)).await.map_err(|error| ([unit.id.name.clone()].into(), error)));
                alone.buffer_unordered(self.bound.get()).filter_map(async |outcome| outcome.err()).collect().await
            }
        });
        let failures = join_all(placing).await;
        self.fail(failures.into_iter().flatten());
    }

    async fn reload(&mut self) {
        let scopes = grouped::<_, _, Vec<_>>(self.live.iter().map(|unit| (unit.id.scope, [unit.id.name.clone()])));
        let reloading =
            scopes.into_iter().filter_map(|(scope, names)| Some((names, self.supervisor(scope)?))).map(async |(names, supervisor)| supervisor.reload().await.map_err(|error| (names, error)));
        let outcomes = join_all(reloading).await;
        self.fail(outcomes.into_iter().filter_map(Result::err));
    }

    async fn change(&mut self, plan: &Plan, stage: &[Change]) -> BTreeSet<ServiceId> {
        let Self { manager, .. } = *self;
        let refused = stage.iter().filter_map(|Change { service, action, .. }| {
            let dependencies = plan.after.get(&service.name).into_iter().flatten().filter(|before| self.failed.contains(*before)).cloned().collect();
            let error = match (NEVec::try_from_vec(dependencies), action) {
                (Some(dependencies), _) => ServiceError::FailedDependencies { service: service.name.clone(), dependencies },
                (None, Action::Overridden(paths)) => ServiceError::Overridden { service: service.clone(), paths: paths.clone() },
                (None, _) => return None,
            };
            Some((vec![service.name.clone()], error))
        });
        let refused = refused.dedup_by(|(left, _), (right, _)| left == right).collect::<Vec<_>>();
        self.fail(refused);
        let accepted = stage.iter().filter(|change| change.is_effective() && !self.failed.contains(&change.service.name)).map(|change| (&change.service, change)).collect::<BTreeMap<_, _>>();
        let is_leaving = |id: &ServiceId| {
            let leaves =
                |Change { action, removed, stop, .. }: &Change| *stop || !removed.is_empty() || matches!((action, manager.manager), (Action::Remove(_), _) | (Action::Restart(_), Manager::Launchd));
            accepted.get(id).copied().is_some_and(leaves)
        };
        self.observe(accepted.values().copied()).await;
        let recorded = self.ids();
        self.each(async |Journal { id, .. }, _| match accepted.get(id).and_then(|change| change.upload.as_ref()) {
            Some((copy, source)) => Ok(manager.machine.upload(source, &manager.staged(id).join(copy.file_name().unwrap_or_default()), 0o755, id.scope.into()).await?),
            None => Ok(()),
        })
        .await;
        self.place(|unit| manager.recorded(unit)).await;
        self.reached = self.live.iter().map(|unit| &unit.id).filter(|id| is_leaving(id)).cloned().collect();
        self.each(async |Journal { id, .. }, supervisor| match (supervisor, accepted.get(id)) {
            (Some(supervisor), Some(change)) if is_leaving(id) => {
                let retired = matches!(change.action, Action::Remove(_)) || change.removed.iter().any(|path| FileKind::of(path) == Some(FileKind::Timer));
                supervisor.stop(&id.name, retired).await
            }
            _ => Ok(()),
        })
        .await;
        self.place(|unit| Ok(accepted.get(&unit.id).map_or_default(|change| manager.placements(change)))).await;
        self.reload().await;
        self.reached.extend(self.live.iter().map(|unit| unit.id.clone()));
        let starting = self.live.iter().filter(|unit| accepted.get(&unit.id).is_some_and(|change| matches!(change.action, Action::Start(_) | Action::Restart(_))));
        let reading = starting.map(async |Journal { id, .. }| self.status(id).await.map(|status| (id.clone(), status)).map_err(|error| (vec![id.name.clone()], error)));
        let (placed, failures): (BTreeMap<_, _>, Vec<_>) = stream::iter(reading).buffered(self.bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        self.fail(failures);
        self.place(|unit| match (accepted.get(&unit.id), placed.get(&unit.id)) {
            (Some(Change { action: Action::Install(_) | Action::Remove(_), .. }), _) => Ok(vec![manager.journal(unit, &Step::Placed)?]),
            (Some(Change { action: action @ (Action::Start(_) | Action::Restart(_)), readiness, .. }), Some(status)) => {
                let former = status.since.filter(|_| matches!(action, Action::Restart(_)) || !status.is_active());
                Ok(vec![manager.journal(unit, &Step::Starting { former, readiness: readiness.clone() })?])
            }
            _ => Ok(Vec::new()),
        })
        .await;
        self.each(async |Journal { id, .. }, supervisor| match (supervisor, accepted.get(id)) {
            (Some(supervisor), Some(Change { action: action @ (Action::Start(_) | Action::Restart(_)), readiness, .. })) => {
                supervisor.start(&id.name, matches!(action, Action::Restart(_))).await?;
                match readiness {
                    Some(readiness) => wait_until_ready_or_exit(supervisor.ended(&id.name), &manager.machine, id.scope, &id.name, readiness).await,
                    None => Ok(()),
                }
            }
            (None, Some(Change { action: Action::Install(_), .. })) => {
                tracing::warn!(service = id.name, reason = %manager.offline(id.scope), "installed and not started");
                Ok(())
            }
            _ => Ok(()),
        })
        .await;
        recorded
    }

    async fn revert(&mut self, reached: &BTreeSet<ServiceId>) {
        let Self { manager, .. } = *self;
        self.each(async |Journal { id, active, .. }, supervisor| match supervisor {
            Some(supervisor) if reached.contains(id) => supervisor.stop(&id.name, !active).await,
            _ => Ok(()),
        })
        .await;
        self.place(|unit| {
            let former = manager.copies(unit).map(|(path, copy)| Placement { path: path.clone(), content: Content::Copy(copy) });
            Ok(iter::once(manager.journal(unit, &Step::Recorded)?).chain(former).collect())
        })
        .await;
        self.reload().await;
        self.each(async |Journal { id, active, .. }, supervisor| match supervisor {
            Some(supervisor) if *active && reached.contains(id) => supervisor.start(&id.name, false).await,
            _ => Ok(()),
        })
        .await;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    // --- [APPLICATION]

    pub async fn apply(&self, plan: &Plan, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let changed = plan.stages().flatten().filter(|change| change.is_effective()).map(|change| &change.service);
        let scopes = iter::chain(changed, &plan.interrupted).map(|id| id.scope).collect();
        let work = async {
            let selected = |id: &ServiceId| plan.selected.as_ref().is_none_or(|names| names.contains(&id.name));
            let (mut transaction, open) = Transaction::resume(self, &plan.owner, &scopes, bound, selected).await?;
            NEVec::try_from_vec(open.into_iter().map(|service| ServiceError::Interrupted { service }).collect()).map_or(Ok(()), Err)?;
            let mut stages = plan.stages.iter();
            while !transaction.errors.iter().any(ServiceError::is_connection_lost)
                && let Some(stage) = stages.next()
            {
                let recorded = transaction.change(plan, stage).await;
                let left = self.settle(&plan.owner, &transaction, recorded).await;
                transaction.errors.extend(left);
            }
            NEVec::try_from_vec(transaction.errors).map_or(Ok(()), Err)
        };
        self.exclusive(&plan.owner, &scopes, work.boxed_local()).await
    }

    pub async fn reconcile(&self, prefix: &str, services: &[Service], bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        self.recover(prefix, bound).await?;
        let observation = self.observe(prefix, services).await?;
        self.apply(&self.plan(prefix, services, &observation)?, bound).await
    }

    fn placements(&self, Change { service, action, removed, upload, .. }: &Change) -> Vec<Placement> {
        let kinds = self.owned_paths(service);
        let files = match action {
            Action::Start(files) | Action::Restart(files) | Action::Install(files) => Some(files),
            Action::Remove(_) => None,
            Action::Unchanged | Action::Overridden(_) => return Vec::new(),
        };
        let written = files.into_iter().flatten().map(|(path, entry)| {
            let content = match entry {
                Entry::Link(target) => Content::Link(target.clone()),
                Entry::File(bytes) => {
                    let mode = match kinds.get(path) {
                        Some(FileKind::Plist | FileKind::Env) => 0o600,
                        _ => 0o644,
                    };
                    Content::File { bytes: bytes.clone(), mode }
                }
            };
            (path.clone(), content)
        });
        let absent = kinds.iter().filter(|(path, kind)| **kind != FileKind::Programs || files.is_none() || removed.contains(*path)).map(|(path, _)| (path.clone(), Content::Absent));
        let uploaded = upload.as_ref().map(|_| (self.program_directory(service), Content::Copy(self.staged(service))));
        absent.chain(written).chain(uploaded).collect::<BTreeMap<_, _>>().into_iter().map(|(path, content)| Placement { path, content }).collect()
    }

    // --- [RECOVERY]

    async fn settle(&self, owner: &str, Transaction { reached, failed, bound, errors, .. }: &Transaction<'_>, recorded: BTreeSet<ServiceId>) -> Vec<ServiceError> {
        let (undone, done) = recorded.into_iter().partition::<BTreeSet<_>, _>(|id| failed.contains(&id.name));
        let settling = async |manager: &Self| {
            let forgotten = manager.forget_journals(&done).await;
            let restoring = async {
                if errors.iter().any(ServiceError::is_connection_lost) && !undone.is_empty() {
                    let scopes = undone.iter().map(|id| id.scope).collect();
                    Transaction::resume(manager, owner, &scopes, *bound, |id| undone.contains(id)).await?;
                }
                manager.revert(owner, &undone, reached, *bound).await
            };
            iter::chain(forgotten, restoring.await.err().into_iter().flatten()).collect::<Vec<_>>()
        };
        match settling(self).await {
            left if left.iter().any(ServiceError::is_connection_lost) => match self.machine.reconnect().await {
                Ok(machine) => settling(&Self { machine, ..self.clone() }).await,
                Err(source) => vec![source.into()],
            },
            left => left,
        }
    }

    pub async fn recover(&self, prefix: &str, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> { self.recover_selected(prefix, bound, |_| true).await }

    pub async fn recover_selected(&self, prefix: &str, bound: NonZero<usize>, is_selected: impl Fn(&ServiceId) -> bool) -> Result<(), NEVec<ServiceError>> {
        let pending = self.journals(prefix, &Scope::ALL.into(), |_| true).await?.into_keys().collect::<Vec<_>>();
        let names = pending.iter().filter(|id| is_selected(id)).map(|id| id.name.as_str()).collect::<BTreeSet<_>>();
        if names.is_empty() {
            return Ok(());
        }
        let scopes = pending.iter().filter(|id| names.contains(id.name.as_str())).map(|id| id.scope).collect();
        let work = async {
            let (_, open) = Transaction::resume(self, prefix, &scopes, bound, |id| names.contains(id.name.as_str())).await?;
            self.revert(prefix, &open, &open, bound).await
        };
        self.exclusive(prefix, &scopes, work.boxed_local()).await
    }

    async fn revert(&self, owner: &str, ids: &BTreeSet<ServiceId>, reached: &BTreeSet<ServiceId>, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let scopes = ids.iter().map(|id| id.scope).collect();
        let held = self.journals(owner, &scopes, |id| ids.contains(id)).await?;
        let journals = held.iter().map(|(id, bytes)| self.decode_journal(id, bytes).map(|(unit, _)| unit));
        let (live, errors): (Vec<_>, Vec<_>) = journals.partition_result();
        let mut transaction = Transaction { live, errors, ..Transaction::open(self, &scopes, bound).await? };
        transaction.revert(reached).await;
        let returned = transaction.ids();
        let left = self.forget_journals(ids.iter().filter(|id| returned.contains(*id) || !held.contains_key(*id))).await;
        NEVec::try_from_vec(iter::chain(transaction.errors, left).collect()).map_or(Ok(()), Err)
    }

    // --- [JOURNALS]

    async fn exclusive(&self, owner: &str, scopes: &BTreeSet<Scope>, work: LocalBoxFuture<'_, Result<(), NEVec<ServiceError>>>) -> Result<(), NEVec<ServiceError>> {
        let locked = scopes.iter().rev().fold(work, |held, &scope| {
            let lock = self.state_path(&ServiceId::new(owner.to_owned(), scope), "lock");
            async move { self.machine.while_locked(&lock, scope.into(), held, |source| NEVec::new(ServiceError::from(source))).await }.boxed_local()
        });
        locked.await
    }

    async fn journals(&self, prefix: &str, scopes: &BTreeSet<Scope>, is_selected: impl Fn(&ServiceId) -> bool) -> Result<BTreeMap<ServiceId, Vec<u8>>, ServiceError> {
        let reading = scopes.iter().map(async |&scope| self.machine.read_folders([self.folders(scope).state.as_path()], prefix, scope.into()).await);
        let journal = |(path, entry): (PathBuf, Entry)| match (self.owned_file(prefix, &path)?, entry) {
            ((id, FileKind::Journal), Entry::File(bytes)) if is_selected(&id) => Some((id, bytes)),
            _ => None,
        };
        join_all(reading).await.into_iter().flatten_ok().process_results(|files| files.filter_map(journal).collect()).map_err(ServiceError::from)
    }

    fn decode_journal(&self, id: &ServiceId, bytes: &[u8]) -> Result<(Journal, Step), ServiceError> { Ok(self.machine.decode(&format!("journal of {id}"), bytes)?) }

    async fn forget_journals(&self, ids: impl IntoIterator<Item = &ServiceId>) -> Vec<ServiceError> {
        let left = ids.into_iter().map(|id| (id.scope, [self.staged(id), self.state_path(id, "journal"), self.state_path(id, "backup")].map(|path| Placement { path, content: Content::Absent })));
        let forgetting = grouped::<_, _, Vec<_>>(left).into_iter().map(|(scope, left)| self.machine.place(left, scope.into()));
        join_all(forgetting).await.into_iter().filter_map(Result::err).map(ServiceError::from).collect()
    }

    fn staged(&self, id: &ServiceId) -> PathBuf { self.program_directory(id).with_file_name(format!(".{}", id.name)) }

    fn copies<'unit>(&self, Journal { id, paths, .. }: &'unit Journal) -> impl Iterator<Item = (&'unit PathBuf, PathBuf)> {
        let backup = self.state_path(id, "backup");
        paths.iter().enumerate().map(move |(index, path)| (path, backup.join(index.to_string())))
    }

    fn recorded(&self, unit: &Journal) -> Result<Vec<Placement>, ServiceError> {
        let copies = self.copies(unit).map(|(path, copy)| Placement { path: copy, content: Content::Copy(path.clone()) });
        Ok(copies.chain([self.journal(unit, &Step::Recorded)?]).collect())
    }

    fn journal(&self, unit: &Journal, step: &Step) -> Result<Placement, ServiceError> {
        Ok(Placement { path: self.state_path(&unit.id, "journal"), content: Content::File { bytes: serde_json::to_vec(&(unit, step)).map_err(io::Error::from)?, mode: 0o600 } })
    }
}
