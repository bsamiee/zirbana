use core::{iter, num::NonZero, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, path::PathBuf};

use futures::future::{LocalBoxFuture, OptionFuture, join_all};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana_machine::files::{Content, Entry, Placement, Source};

use crate::errors::ServiceError;
use crate::files::Claims;
use crate::manager::{ServiceManager, Supervisor};
use crate::plan::{Action, Change, Plan};
use crate::readiness::{is_ready, wait_until_ready_or_exit};
use crate::service::{FileKind, Readiness, Service, ServiceId, grouped};
use crate::status::{ActiveState, ProcessState, ServiceStatus};
use crate::supervision::{Scope, ServiceReload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Serialize)]
struct Journal {
    id: ServiceId,
    active: bool,
    process: Process,
    paths: Vec<PathBuf>,
    files: BTreeSet<PathBuf>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
enum Process {
    Replaced,
    Kept { pid: NonZero<u32>, reload: Option<(ServiceReload, Duration)> },
}

#[derive(Debug, Deserialize, Serialize)]
enum Step {
    Recorded,
    Changing,
    Placed,
    Starting { former: Option<Timestamp>, readiness: Option<Box<Readiness>> },
    Reloaded { pid: NonZero<u32>, readiness: Option<Box<Readiness>> },
}

struct Unit<'run> {
    journal: Journal,
    change: Option<&'run Change> = None,
    is_touched: bool = false,
    is_failed: bool = false,
}

struct Transaction<'run> {
    manager: &'run ServiceManager,
    supervisors: BTreeMap<Scope, Option<Box<dyn Supervisor + 'run>>>,
    bound: NonZero<usize>,
    units: Vec<Unit<'run>>,
    failed: BTreeSet<String>,
    errors: Vec<ServiceError>,
}

impl<'run> Transaction<'run> {
    async fn open(manager: &'run ServiceManager, scopes: &BTreeSet<Scope>, bound: NonZero<usize>) -> Result<Self, ServiceError> {
        let connecting = scopes.iter().map(async |&scope| manager.connect(scope, scope.into(), None).await.map(|supervisor| (scope, supervisor)));
        let supervisors = join_all(connecting).await.into_iter().collect::<Result<_, _>>()?;
        Ok(Self { manager, supervisors, bound, units: Vec::new(), failed: BTreeSet::new(), errors: Vec::new() })
    }

    async fn resume(
        manager: &'run ServiceManager,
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
        match step {
            Step::Placed => Ok(true),
            Step::Recorded | Step::Changing => Ok(false),
            Step::Starting { former, readiness } => {
                let is_started = |status: &ServiceStatus| {
                    let is_running = status.finished || status.is_active() && status.active != Some(ActiveState::Activating);
                    is_running && (status.since.is_none() || status.since != *former)
                };
                self.is_live(id, readiness.as_deref(), is_started).await
            }
            Step::Reloaded { pid, readiness } => self.is_live(id, readiness.as_deref(), |status| status.process == ProcessState::Running { pid: *pid }).await,
        }
    }

    async fn is_untouched(&self, Journal { id, active, .. }: &Journal, step: &Step) -> Result<bool, ServiceError> {
        match (step, self.supervisor(id.scope)) {
            (Step::Recorded, Some(supervisor)) => Ok(supervisor.status(&id.name).await?.is_active() == *active),
            _ => Ok(false),
        }
    }

    async fn is_live(&self, id: &ServiceId, readiness: Option<&Readiness>, is_changed: impl Fn(&ServiceStatus) -> bool) -> Result<bool, ServiceError> {
        let Some(supervisor) = self.supervisor(id.scope) else { return Ok(false) };
        match (is_changed(&supervisor.status(&id.name).await?), readiness) {
            (true, Some(readiness)) => is_ready(&self.manager.machine, id.scope, &id.name, readiness).await,
            (changed, _) => Ok(changed),
        }
    }

    fn supervisor(&self, scope: Scope) -> Option<&dyn Supervisor> { self.supervisors.get(&scope).and_then(Option::as_deref) }

    fn is_connected(&self) -> bool { !self.errors.iter().any(ServiceError::is_connection_lost) }

    fn open_units(&self) -> impl Iterator<Item = &Unit<'run>> { self.units.iter().filter(|unit| !unit.is_failed) }

    fn fail(&mut self, failures: impl IntoIterator<Item = (Vec<String>, ServiceError)>) {
        for (names, error) in failures {
            self.failed.extend(names);
            self.errors.push(error);
        }
        self.units.iter_mut().for_each(|unit| unit.is_failed = self.failed.contains(&unit.journal.id.name));
    }

    fn touch(&mut self, is_reached: impl Fn(&Change) -> bool) {
        let reached = self.units.iter_mut().filter(|unit| !unit.is_failed && unit.change.is_some_and(&is_reached));
        reached.for_each(|unit| unit.is_touched = true);
    }

    // --- [PASSES]

    async fn observe(&mut self, changes: impl IntoIterator<Item = &'run Change>) {
        let observing = changes.into_iter().map(async |change| self.unit(change).await.map_err(|error| (vec![change.service.name.clone()], error)));
        let observed = stream::iter(observing).buffered(self.bound.get()).collect::<Vec<_>>().await;
        let (units, failures): (Vec<_>, Vec<_>) = observed.into_iter().partition_result();
        self.units = units;
        self.fail(failures);
    }

    async fn unit(&self, change: &'run Change) -> Result<Unit<'run>, ServiceError> {
        let Change { service: id, action, files, reload, readiness, .. } = change;
        let status = match (self.supervisor(id.scope), action) {
            (Some(supervisor), _) => supervisor.status(&id.name).await?,
            (None, Action::Start | Action::Restart | Action::Reload) => return Err(self.manager.offline(id.scope)),
            (None, Action::Unchanged | Action::Install | Action::Stop | Action::Remove | Action::Overridden(_)) => ServiceStatus::default(),
        };
        let owned = self.manager.owned_paths(id);
        ServiceManager::overrides(&owned, Some(&status), &BTreeMap::new()).map_or(Ok(()), |paths| Err(ServiceError::Overridden { service: id.clone(), paths }))?;
        let process = match (action, status.process) {
            (Action::Reload, ProcessState::Running { pid }) => Process::Kept { pid, reload: reload.clone().map(|by| (by, Readiness::start_limit(readiness.as_deref()))) },
            _ => Process::Replaced,
        };
        let journal = Journal { id: id.clone(), active: status.is_active(), process, paths: owned.into_keys().collect(), files: files.keys().cloned().collect() };
        Ok(Unit { journal, change: Some(change), .. })
    }

    async fn each(&mut self, work: impl AsyncFn(&Unit<'run>, Option<&dyn Supervisor>) -> Result<(), ServiceError>) {
        let outcomes = stream::iter(self.open_units()).map(async |unit| {
            let Journal { id, .. } = &unit.journal;
            work(unit, self.supervisor(id.scope)).await.map_err(|error| (vec![id.name.clone()], error))
        });
        let failures = outcomes.buffer_unordered(self.bound.get()).filter_map(async |outcome| outcome.err()).collect::<Vec<_>>().await;
        self.fail(failures);
    }

    async fn batch(&mut self, work: impl AsyncFn(Scope, Option<&dyn Supervisor>, &[&Unit<'run>]) -> Result<(), ServiceError>) {
        let scopes = grouped::<_, _, Vec<_>>(self.open_units().map(|unit| (unit.journal.id.scope, [unit])));
        let working = scopes.into_iter().map(async |(scope, units)| match work(scope, self.supervisor(scope), &units).await {
            Ok(()) => Vec::new(),
            Err(error) if units.len() == 1 || error.is_connection_lost() => vec![(units.iter().map(|unit| unit.journal.id.name.clone()).collect(), error)],
            Err(_) => {
                let alone = stream::iter(&units).map(async |unit| {
                    let outcome = work(scope, self.supervisor(scope), slice::from_ref(unit)).await;
                    outcome.map_err(|error| ([unit.journal.id.name.clone()].into(), error))
                });
                alone.buffer_unordered(self.bound.get()).filter_map(async |outcome| outcome.err()).collect().await
            }
        });
        let failures = join_all(working).await;
        self.fail(failures.into_iter().flatten());
    }

    async fn reload_units(&mut self) {
        let scopes = grouped::<_, _, Vec<_>>(self.open_units().map(|unit| (unit.journal.id.scope, [unit.journal.id.name.clone()])));
        let reloading = scopes.into_iter().filter_map(|(scope, names)| Some((names, self.supervisor(scope)?)));
        let outcomes = join_all(reloading.map(async |(names, supervisor)| supervisor.reload_units().await.map_err(|error| (names, error)))).await;
        self.fail(outcomes.into_iter().filter_map(Result::err));
    }

    // --- [DIRECTIONS]

    async fn change(&mut self, plan: &'run Plan, stage: &'run [Change]) {
        let manager = self.manager;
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
        self.units.clear();
        self.fail(refused);
        let accepted = stage.iter().filter(|change| change.is_effective() && !self.failed.contains(&change.service.name)).collect::<Vec<_>>();
        self.observe(accepted).await;
        self.each(async |unit, _| manager.upload(unit).await).await;
        self.batch(async |scope, _, units| manager.write(scope, units.iter().map(|unit| manager.recorded(&unit.journal))).await).await;
        self.touch(|change| change.is_stopped_first(manager.manager));
        self.each(async |unit, supervisor| match (supervisor, unit.change) {
            (Some(supervisor), Some(change)) if unit.is_touched && change.is_retired() => supervisor.retire(&unit.journal.id.name).await,
            (Some(supervisor), Some(_)) if unit.is_touched => supervisor.stop(&unit.journal.id.name).await,
            _ => Ok(()),
        })
        .await;
        let planned = plan.stages().flatten().filter(|change| change.is_effective() && !self.failed.contains(&change.service.name)).map(|change| &change.service).collect::<BTreeSet<_>>();
        self.batch(async |scope, _, units| {
            let changes = units.iter().filter_map(|unit| unit.change).collect::<Vec<_>>();
            let paths = changes.iter().flat_map(|change| change.files.keys()).map(PathBuf::as_path).collect();
            let placements = |claims: &Claims<'_>| {
                let steps = units.iter().map(|unit| manager.journal(&unit.journal, &Step::Changing)).collect::<Result<Vec<_>, _>>()?;
                let own = changes.iter().flat_map(|change| manager.placements(change));
                Ok::<_, ServiceError>(steps.into_iter().chain(own).chain(claims.placements(&planned, &changes)?).collect::<Vec<_>>())
            };
            manager.place_files(scope, paths, placements).await
        })
        .await;
        self.reload_units().await;
        self.touch(|_| true);
        self.each(async |Unit { journal: Journal { id, process, .. }, .. }, supervisor| match (supervisor, process) {
            (Some(supervisor), Process::Kept { reload: Some((reload, within)), .. }) => supervisor.reload(&id.name, reload, *within).await,
            _ => Ok(()),
        })
        .await;
        self.batch(async |scope, supervisor, units| manager.write(scope, join_all(units.iter().map(async |unit| manager.step(unit, supervisor).await)).await).await).await;
        self.each(async |unit, supervisor| manager.start(unit, supervisor).await).await;
    }

    async fn revert(&mut self) {
        let manager = self.manager;
        self.each(async |Unit { journal: Journal { id, active, process, .. }, is_touched, .. }, supervisor| match (supervisor, process) {
            (Some(supervisor), Process::Replaced) if *is_touched && *active => supervisor.stop(&id.name).await,
            (Some(supervisor), Process::Replaced) if *is_touched => supervisor.retire(&id.name).await,
            _ => Ok(()),
        })
        .await;
        self.batch(async |scope, _, units| {
            let journals = || units.iter().map(|unit| &unit.journal);
            let records = journals().filter(|journal| !journal.files.is_empty()).filter_map(|journal| {
                let record = manager.record_path(&journal.id);
                Some((&journal.id, manager.copies(journal).find(|(path, _)| **path == record)?.1))
            });
            let former = manager.former_records(scope, records.collect()).await?;
            let owned = journals().flat_map(|journal| manager.copies(journal).take(journal.paths.len())).map(|(path, copy)| Placement { path: path.clone(), content: Content::Copy(copy) });
            let files = journals().flat_map(|journal| manager.copies(journal).skip(journal.paths.len()).map(move |(path, copy)| (&journal.id, path, copy)));
            let recorded = journals().map(|journal| manager.journal(journal, &Step::Changing)).collect::<Result<Vec<_>, _>>()?;
            let paths = journals().flat_map(|journal| &journal.files).map(PathBuf::as_path).collect();
            manager.place_files(scope, paths, |claims| Ok(recorded.into_iter().chain(owned).chain(claims.restored(former, files)).collect())).await
        })
        .await;
        self.reload_units().await;
        self.each(async |Unit { journal: Journal { id, active, process, .. }, is_touched, .. }, supervisor| match (supervisor, process) {
            (Some(supervisor), Process::Replaced) if *active && *is_touched => supervisor.start(&id.name).await,
            (Some(supervisor), Process::Kept { pid, reload }) if *is_touched => match supervisor.status(&id.name).await?.process {
                ProcessState::Running { pid: running } if running == *pid => OptionFuture::from(reload.as_ref().map(|(by, within)| supervisor.reload(&id.name, by, *within))).await.unwrap_or(Ok(())),
                ProcessState::Running { .. } | ProcessState::NotLoaded | ProcessState::Ended(_) => supervisor.restart(&id.name).await,
            },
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
            while transaction.is_connected()
                && let Some(stage) = stages.next()
            {
                transaction.change(plan, stage).await;
                let left = self.settle(&plan.owner, &transaction).await;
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

    // --- [STEPS]

    async fn upload(&self, Unit { journal: Journal { id, .. }, change, .. }: &Unit<'_>) -> Result<(), ServiceError> {
        let Some((copy, source)) = change.and_then(|change| change.upload.as_ref()) else { return Ok(()) };
        let staged = self.staged(id).join(copy.file_name().unwrap_or_default());
        Ok(self.machine.place([(staged, Content::File { source: Source::File(source.clone()), mode: 0o755, .. })], id.scope.into()).await.map(drop)?)
    }

    fn placements(&self, Change { service, action, units, removed, upload, .. }: &Change) -> Vec<Placement> {
        let kinds = self.owned_paths(service);
        let written = units.iter().map(|(path, entry)| {
            let content = match (entry, kinds.get(path)) {
                (Entry::Link(target), _) => Content::Link(target.clone()),
                (Entry::File(bytes), Some(FileKind::Plist | FileKind::Env | FileKind::Record)) => Content::file(bytes.clone(), 0o600),
                (Entry::File(bytes), _) => Content::file(bytes.clone(), 0o644),
            };
            (path.clone(), content)
        });
        let absent = kinds.iter().filter(|(path, kind)| **kind != FileKind::Programs || *action == Action::Remove || removed.contains(*path)).map(|(path, _)| (path.clone(), Content::Absent));
        let uploaded = upload.as_ref().map(|_| (self.program_directory(service), Content::Copy(self.staged(service))));
        absent.chain(written).chain(uploaded).collect::<BTreeMap<_, _>>().into_iter().map(|(path, content)| Placement { path, content }).collect()
    }

    async fn step(&self, Unit { journal, change, .. }: &Unit<'_>, supervisor: Option<&dyn Supervisor>) -> Result<Vec<Placement>, ServiceError> {
        let Some(Change { action, readiness, .. }) = change else { return Ok(Vec::new()) };
        let step = match (action, &journal.process, supervisor) {
            (Action::Install | Action::Stop | Action::Remove, ..) => Step::Placed,
            (Action::Start | Action::Restart | Action::Reload, Process::Kept { pid, .. }, _) => Step::Reloaded { pid: *pid, readiness: readiness.clone() },
            (Action::Start | Action::Restart | Action::Reload, Process::Replaced, Some(supervisor)) => {
                let status = supervisor.status(&journal.id.name).await?;
                Step::Starting { former: status.since.filter(|_| *action != Action::Start || !status.is_active()), readiness: readiness.clone() }
            }
            (Action::Start | Action::Restart | Action::Reload, Process::Replaced, None) | (Action::Unchanged | Action::Overridden(_), ..) => return Ok(Vec::new()),
        };
        Ok(vec![self.journal(journal, &step)?])
    }

    async fn start(&self, Unit { journal: Journal { id, process, .. }, change, .. }: &Unit<'_>, supervisor: Option<&dyn Supervisor>) -> Result<(), ServiceError> {
        let (supervisor, action, readiness) = match (supervisor, change) {
            (Some(supervisor), Some(Change { action: action @ (Action::Start | Action::Restart | Action::Reload), readiness, .. })) => (supervisor, action, readiness),
            (None, Some(Change { action: Action::Install | Action::Stop, .. })) => {
                tracing::warn!(service = id.name, reason = %self.offline(id.scope), "installed and not started");
                return Ok(());
            }
            _ => return Ok(()),
        };
        match (process, action) {
            (Process::Kept { .. }, _) => (),
            (Process::Replaced, Action::Start) => supervisor.start(&id.name).await?,
            (Process::Replaced, _) => supervisor.restart(&id.name).await?,
        }
        let waiting = readiness.as_deref().map(|readiness| wait_until_ready_or_exit(supervisor.ended(&id.name), &self.machine, id.scope, &id.name, readiness));
        OptionFuture::from(waiting).await.transpose()?;
        let Process::Kept { pid, .. } = process else { return Ok(()) };
        match supervisor.status(&id.name).await?.process {
            ProcessState::Running { pid: running } if running == *pid => Ok(()),
            other => Err(ServiceError::ReloadEnded { service: id.name.clone(), process: other }),
        }
    }

    // --- [RECOVERY]

    async fn settle(&self, owner: &str, transaction: &Transaction<'_>) -> Vec<ServiceError> {
        let undone = transaction.units.iter().filter(|unit| unit.is_failed).map(|unit| (unit.journal.id.clone(), unit.is_touched)).collect::<BTreeMap<_, _>>();
        let bound = transaction.bound;
        let settling = async |manager: &Self| {
            let forgotten = manager.forget_journals(transaction.open_units().map(|unit| &unit.journal.id)).await;
            let restoring = async {
                if !transaction.is_connected() && !undone.is_empty() {
                    let scopes = undone.keys().map(|id| id.scope).collect();
                    Transaction::resume(manager, owner, &scopes, bound, |id| undone.contains_key(id)).await?;
                }
                manager.revert(owner, &undone, bound).await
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
            self.revert(prefix, &open.into_iter().map(|id| (id, true)).collect(), bound).await
        };
        self.exclusive(prefix, &scopes, work.boxed_local()).await
    }

    async fn revert(&self, owner: &str, undone: &BTreeMap<ServiceId, bool>, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let scopes = undone.keys().map(|id| id.scope).collect();
        let held = self.journals(owner, &scopes, |id| undone.contains_key(id)).await?;
        let mut transaction = Transaction::open(self, &scopes, bound).await?;
        let reading = held.iter().map(async |(id, bytes)| {
            let (journal, step) = self.decode_journal(id, bytes)?;
            let is_touched = undone.get(id) == Some(&true) && !transaction.is_untouched(&journal, &step).await?;
            Ok::<_, ServiceError>(Unit { journal, is_touched, .. })
        });
        (transaction.units, transaction.errors) = stream::iter(reading).buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        transaction.revert().await;
        let returned = transaction.open_units().map(|unit| &unit.journal.id).collect::<BTreeSet<_>>();
        let left = self.forget_journals(undone.keys().filter(|id| returned.contains(id) || !held.contains_key(*id))).await;
        NEVec::try_from_vec(iter::chain(transaction.errors, left).collect()).map_or(Ok(()), Err)
    }

    // --- [JOURNALS]

    async fn exclusive(&self, owner: &str, scopes: &BTreeSet<Scope>, work: LocalBoxFuture<'_, Result<(), NEVec<ServiceError>>>) -> Result<(), NEVec<ServiceError>> {
        self.while_locked(scopes.iter().map(|&scope| (scope, self.state_path(&ServiceId::new(owner.to_owned(), scope), "lock"))).collect(), work).await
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

    async fn write(&self, scope: Scope, placements: impl IntoIterator<Item = Result<Vec<Placement>, ServiceError>>) -> Result<(), ServiceError> {
        let placements = placements.into_iter().flatten_ok().collect::<Result<Vec<_>, _>>()?;
        Ok(Box::pin(self.machine.place(placements, scope.into())).await.map(drop)?)
    }

    fn copies<'unit>(&self, Journal { id, paths, files, .. }: &'unit Journal) -> impl Iterator<Item = (&'unit PathBuf, PathBuf)> {
        let backup = self.state_path(id, "backup");
        iter::chain(paths, files).enumerate().map(move |(index, path)| (path, backup.join(index.to_string())))
    }

    fn recorded(&self, unit: &Journal) -> Result<Vec<Placement>, ServiceError> {
        let copies = self.copies(unit).map(|(path, copy)| Placement { path: copy, content: Content::Copy(path.clone()) });
        Ok(copies.chain([self.journal(unit, &Step::Recorded)?]).collect())
    }

    fn journal(&self, unit: &Journal, step: &Step) -> Result<Placement, ServiceError> {
        Ok(Placement { path: self.state_path(&unit.id, "journal"), content: Content::file(serde_json::to_vec(&(unit, step)).map_err(io::Error::from)?, 0o600) })
    }
}
