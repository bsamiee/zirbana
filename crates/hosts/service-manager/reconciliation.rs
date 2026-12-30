use core::{iter, num::NonZero, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::{LocalBoxFuture, OptionFuture, join_all};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use zirbana_machine::files::{Content, Entry, Placement, Source};

use crate::collections::grouped;
use crate::errors::{Failure, ServiceError};
use crate::files::{Claims, FileChange};
use crate::journal::{Journal, Stage, Undo};
use crate::manager::ServiceManager;
use crate::plan::{Action, Change, Group, Plan, Process, Removal, Update, Upload};
use crate::readiness::{is_ready, wait_until_ready_or_exit};
use crate::service::{FileKind, Readiness, Service, ServiceId};
use crate::status::{ProcessState, ServiceStatus};
use crate::supervision::{Manager, Scope, ServiceReload};
use crate::supervisor::Supervisor;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [WORK]

#[derive(Debug, Clone, Copy)]
enum Departure {
    None,
    Stop,
    Retire,
}

#[derive(Debug, Clone, Copy)]
enum Work<'plan> {
    Update(&'plan Update),
    Remove(&'plan Removal),
}

impl<'plan> Work<'plan> {
    const fn files(self) -> &'plan BTreeMap<PathBuf, FileChange> {
        match self {
            Self::Update(update) => &update.files,
            Self::Remove(removal) => &removal.files,
        }
    }

    fn departure(self, manager: Manager) -> Departure {
        let Self::Update(Update { superseded, process, .. }) = self else { return Departure::Retire };
        let has_superseded = |kind| superseded.iter().any(|path| FileKind::of(path) == Some(kind));
        match process {
            _ if has_superseded(FileKind::Timer) => Departure::Retire,
            _ if has_superseded(FileKind::Service) => Departure::Stop,
            Process::Stop => Departure::Stop,
            Process::Restart { .. } if manager == Manager::Launchd => Departure::Stop,
            Process::Keep | Process::Start { .. } | Process::Restart { .. } | Process::Reload { .. } => Departure::None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Launch<'plan> {
    None,
    Start { readiness: Option<&'plan Readiness> },
    Restart { readiness: Option<&'plan Readiness> },
    Reload { pid: NonZero<u32>, by: Option<&'plan ServiceReload>, readiness: Option<&'plan Readiness> },
}

impl<'plan> Launch<'plan> {
    const fn new(work: Work<'plan>, status: &ServiceStatus) -> Self {
        let Work::Update(Update { process, .. }) = work else { return Self::None };
        match (process, status.process) {
            (Process::Keep | Process::Stop, _) => Self::None,
            (Process::Start { readiness }, _) => Self::Start { readiness: readiness.as_ref() },
            (Process::Reload { by, readiness }, ProcessState::Running { pid }) => Self::Reload { pid, by: by.as_ref(), readiness: readiness.as_ref() },
            (Process::Restart { readiness } | Process::Reload { readiness, .. }, _) => Self::Restart { readiness: readiness.as_ref() },
        }
    }

    const fn readiness(self) -> Option<&'plan Readiness> {
        match self {
            Self::None => None,
            Self::Start { readiness } | Self::Restart { readiness } | Self::Reload { readiness, .. } => readiness,
        }
    }

    fn stage(self, status: &ServiceStatus) -> Stage {
        let readiness = self.readiness().cloned();
        match self {
            Self::None => Stage::Placed,
            Self::Start { .. } => Stage::Starting { after: status.since.filter(|_| !status.is_active()), readiness },
            Self::Restart { .. } => Stage::Starting { after: status.since, readiness },
            Self::Reload { pid, .. } => Stage::Reloaded { pid, readiness },
        }
    }
}

struct Changing<'plan> {
    id: &'plan ServiceId,
    work: Work<'plan>,
    launch: Launch<'plan>,
    journal: Journal,
}

impl AsRef<ServiceId> for Changing<'_> {
    fn as_ref(&self) -> &ServiceId { self.id }
}

struct Reverting {
    journal: Journal,
    stage: Stage,
    status: Option<ServiceStatus>,
}

impl AsRef<ServiceId> for Reverting {
    fn as_ref(&self) -> &ServiceId { &self.journal.id }
}

impl Reverting {
    fn undo(&self) -> Undo<'_> { self.status.as_ref().map_or(Undo::Keep, |status| self.journal.undo(&self.stage, status)) }
}

// --- [OUTCOMES]

struct Outcome<T> {
    passed: Vec<T>,
    failures: Vec<Failure>,
}

impl<T: AsRef<ServiceId>> Outcome<T> {
    fn new(items: impl IntoIterator<Item = T>, failures: Vec<Failure>) -> Self {
        let has_failed = |item: &T| failures.iter().any(|failure| failure.services.contains(&item.as_ref().name));
        Self { passed: items.into_iter().filter(|item| !has_failed(item)).collect(), failures }
    }

    async fn then<U: AsRef<ServiceId>>(self, next: impl AsyncFnOnce(Vec<T>) -> Outcome<U>) -> Outcome<U> {
        let Outcome { passed, failures } = next(self.passed).await;
        Outcome::new(passed, self.failures.into_iter().chain(failures).collect())
    }
}

impl<T: AsRef<ServiceId>> FromIterator<(String, Result<T, ServiceError>)> for Outcome<T> {
    fn from_iter<Outcomes: IntoIterator<Item = (String, Result<T, ServiceError>)>>(outcomes: Outcomes) -> Self {
        let (items, failures): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_map(|(name, outcome)| match outcome {
            Ok(item) => Either::Left(item),
            Err(error) => Either::Right(Failure { services: [name].into(), error }),
        });
        Self::new(items, failures)
    }
}

impl<T: AsRef<ServiceId>> FromIterator<Self> for Outcome<T> {
    fn from_iter<Outcomes: IntoIterator<Item = Self>>(outcomes: Outcomes) -> Self {
        let (passed, failures): (Vec<_>, Vec<_>) = outcomes.into_iter().map(|Self { passed, failures }| (passed, failures)).unzip();
        Self::new(passed.into_iter().flatten(), failures.into_iter().flatten().collect())
    }
}

// --- [TRANSACTIONS]

struct Transaction<'run> {
    group: Group<'run>,
    supervisors: BTreeMap<Scope, Option<Box<dyn Supervisor + 'run>>>,
}

impl<'run> Transaction<'run> {
    async fn open(group: Group<'run>, scopes: &BTreeSet<Scope>) -> Result<Self, ServiceError> {
        let manager = group.manager;
        let connecting = scopes.iter().map(async |&scope| manager.connect(scope, scope.into(), None).await.map(|supervisor| (scope, supervisor)));
        Ok(Self { group, supervisors: join_all(connecting).await.into_iter().collect::<Result<_, _>>()? })
    }

    fn supervisor(&self, scope: Scope) -> Option<&dyn Supervisor> { self.supervisors.get(&scope).and_then(Option::as_deref) }

    async fn status(&self, id: &ServiceId) -> Result<Option<ServiceStatus>, ServiceError> {
        OptionFuture::from(self.supervisor(id.scope).map(|supervisor| supervisor.status(&id.name))).await.transpose()
    }

    async fn each<T: AsRef<ServiceId>>(&self, items: Vec<T>, work: impl AsyncFn(&T, Option<&dyn Supervisor>) -> Result<(), ServiceError>) -> Outcome<T> {
        let working = stream::iter(items).map(async |item| {
            let outcome = work(&item, self.supervisor(item.as_ref().scope)).await;
            (item.as_ref().name.clone(), outcome.map(|()| item))
        });
        working.buffer_unordered(self.group.bound.get()).collect::<Vec<_>>().await.into_iter().collect()
    }

    async fn together<T: AsRef<ServiceId>>(&self, items: Vec<T>, work: impl AsyncFn(Scope, &[T]) -> Result<(), ServiceError>) -> Outcome<T> {
        let scopes = grouped::<_, _, Vec<_>>(items.into_iter().map(|item| (item.as_ref().scope, [item])));
        let working = scopes.into_iter().map(async |(scope, items)| {
            let outcome = work(scope, &items).await;
            match outcome {
                Ok(()) => Outcome::new(items, Vec::new()),
                Err(error) if items.len() == 1 || error.is_connection_lost() => {
                    let failure = Failure::new(items.iter().map(AsRef::as_ref), error);
                    Outcome::new(items, vec![failure])
                }
                Err(_) => self.each(items, async |item, _| work(scope, slice::from_ref(item)).await).await,
            }
        });
        join_all(working).await.into_iter().collect()
    }

    // --- [CHANGES]

    async fn change(&self, plan: &'run Plan, stage: &'run [Change], blocked: &BTreeSet<String>) -> Vec<Failure> {
        let manager = self.group.manager;
        let observing = stage.iter().filter_map(|change| change.admit(blocked)).map(async |(id, work)| {
            let changing = async { self.changing(id, work?).await };
            (id.name.clone(), changing.await)
        });
        let observed = stream::iter(observing).buffered(self.group.bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Outcome<_>>();
        let ids = observed.passed.iter().map(|item| item.id).collect::<BTreeSet<_>>();
        let elsewhere = plan.effective().filter(|id| !blocked.contains(&id.name) && stage.iter().all(|change| change.service != **id)).collect::<BTreeSet<_>>();
        let changed = observed
            .then(async |items| self.together(items, async |scope, items| manager.record(scope, items).await).await)
            .await
            .then(async |items| self.each(items, async |item, _| manager.upload(item.id, item.work).await).await)
            .await
            .then(async |items| {
                self.each(items, async |Changing { id, work, .. }, supervisor| match (supervisor, work.departure(manager.manager)) {
                    (Some(supervisor), Departure::Stop) => supervisor.stop(&id.name).await.map(drop),
                    (Some(supervisor), Departure::Retire) => supervisor.retire(&id.name).await,
                    (Some(_), Departure::None) | (None, _) => Ok(()),
                })
                .await
            })
            .await
            .then(async |items| {
                let planned = elsewhere.iter().copied().chain(items.iter().map(|item| item.id)).collect::<BTreeSet<_>>();
                self.together(items, async |scope, items| self.replace(scope, items, &planned).await).await
            })
            .await
            .then(async |items| {
                self.each(items, async |Changing { id, journal, .. }, supervisor| match (supervisor, &journal.reload) {
                    (Some(supervisor), Some((reload, within))) => supervisor.reload(&id.name, reload, *within).await,
                    (Some(_), None) | (None, _) => Ok(()),
                })
                .await
            })
            .await
            .then(async |items| self.together(items, async |scope, items| self.advance(scope, items).await).await)
            .await
            .then(async |items| self.each(items, async |item, supervisor| manager.launch(item, supervisor).await).await)
            .await;
        if is_disconnected(&changed.failures) {
            return changed.failures;
        }
        let (finished, failed) = ids.into_iter().partition::<BTreeSet<_>, _>(|id| changed.passed.iter().any(|item| item.id == *id));
        let left = iter::chain(manager.forget(finished).await, self.undo(&failed).await);
        changed.failures.into_iter().chain(left).collect()
    }

    async fn changing(&self, id: &'run ServiceId, work: Work<'run>) -> Result<Changing<'run>, ServiceError> {
        let manager = self.group.manager;
        let status = self.status(id).await?.unwrap_or_default();
        manager.overrides(id, Some(&status), &BTreeMap::new()).map_or(Ok(()), |paths| Err(ServiceError::Overridden { service: id.clone(), paths }))?;
        let launch = Launch::new(work, &status);
        (self.supervisor(id.scope).is_some() || id.scope == Scope::User && matches!(launch, Launch::None)).ok_or_else(|| manager.offline(id.scope))?;
        let reload = match launch {
            Launch::Reload { by: Some(by), readiness, .. } => Some((by.clone(), Readiness::start_limit(readiness))),
            Launch::Reload { by: None, .. } | Launch::None | Launch::Start { .. } | Launch::Restart { .. } => None,
        };
        Ok(Changing { id, work, launch, journal: Journal::new(manager, id, &status, reload, work.files().keys().cloned().collect()) })
    }

    async fn replace(&self, scope: Scope, items: &[Changing<'_>], planned: &BTreeSet<&ServiceId>) -> Result<(), ServiceError> {
        let manager = self.group.manager;
        let paths = items.iter().flat_map(|item| item.work.files().keys()).map(PathBuf::as_path).collect();
        let placements = |claims: &Claims<'_>| {
            let stages = items.iter().map(|item| manager.reached(item.id, &Stage::Replacing)).collect::<Result<Vec<_>, _>>()?;
            let files = claims.placements(planned, &items.iter().map(|item| (item.id, item.work.files())).collect::<Vec<_>>())?;
            let units = items.iter().flat_map(|item| manager.placements(item.id, item.work));
            Ok::<_, ServiceError>(stages.into_iter().chain(units).chain(files).collect::<Vec<_>>())
        };
        manager.place_files(scope, paths, placements).await?;
        self.reload_units(scope).await
    }

    async fn advance(&self, scope: Scope, items: &[Changing<'_>]) -> Result<(), ServiceError> {
        let advancing = items.iter().map(async |Changing { id, launch, .. }| {
            let status = match launch {
                Launch::Start { .. } | Launch::Restart { .. } => self.status(id).await?.unwrap_or_default(),
                Launch::None | Launch::Reload { .. } => ServiceStatus::default(),
            };
            self.group.manager.reached(id, &launch.stage(&status))
        });
        self.group.manager.write(scope, join_all(advancing).await.into_iter().collect::<Result<_, _>>()?).await
    }

    async fn reload_units(&self, scope: Scope) -> Result<(), ServiceError> { OptionFuture::from(self.supervisor(scope).map(Supervisor::reload_units)).await.unwrap_or(Ok(())) }

    // --- [RECOVERY]

    async fn is_complete(&self, id: &ServiceId, stage: &Stage) -> Result<bool, ServiceError> {
        let status = self.status(id).await?.unwrap_or_default();
        match (stage.is_reached(&status), stage.readiness()) {
            (true, Some(readiness)) => is_ready(&self.group.manager.machine, id.scope, &id.name, readiness).await,
            (is_reached, _) => Ok(is_reached),
        }
    }

    async fn undo(&self, ids: &BTreeSet<&ServiceId>) -> Vec<Failure> {
        if ids.is_empty() {
            return Vec::new();
        }
        let group = Group { is_selected: &|id| ids.contains(id), ..self.group };
        match group.stages(&ids.iter().map(|id| id.scope).collect()).await {
            Ok(stages) => {
                let forgotten = self.group.manager.forget(ids.iter().copied().filter(|id| !stages.contains_key(*id))).await;
                iter::chain(forgotten, self.revert(stages).await).collect()
            }
            Err(error) => vec![Failure::new(ids.iter().copied(), error)],
        }
    }

    async fn reverting(&self, id: &ServiceId, stage: &[u8]) -> Result<Option<Reverting>, ServiceError> {
        let manager = self.group.manager;
        let stage = manager.stage(id, stage)?;
        let Some(journal) = manager.journal(id).await? else { return Ok(None) };
        Ok(Some(Reverting { journal, stage, status: self.status(id).await? }))
    }

    async fn revert(&self, stages: BTreeMap<ServiceId, Vec<u8>>) -> Vec<Failure> {
        let manager = self.group.manager;
        let reading = stages.into_iter().map(async |(id, stage)| {
            let reverting = self.reverting(&id, &stage).await;
            (id, reverting)
        });
        let read = stream::iter(reading).buffered(self.group.bound.get()).collect::<Vec<_>>().await;
        let (settled, reverting): (Vec<_>, Vec<_>) = read.into_iter().partition_map(|(id, reverting)| match reverting.transpose() {
            None => Either::Left(id),
            Some(reverting) => Either::Right((id.name, reverting)),
        });
        let restored = reverting
            .into_iter()
            .collect::<Outcome<Reverting>>()
            .then(async |items| {
                self.each(items, async |item, supervisor| match (supervisor, item.undo()) {
                    (Some(supervisor), Undo::Start) => supervisor.stop(&item.journal.id.name).await.map(drop),
                    (Some(supervisor), Undo::Retire) => supervisor.retire(&item.journal.id.name).await,
                    (Some(_), Undo::Keep | Undo::Reload(..)) | (None, _) => Ok(()),
                })
                .await
            })
            .await
            .then(async |items| {
                self.together(items, async |scope, items| {
                    manager.restore(scope, &items.iter().map(|item| &item.journal).collect::<Vec<_>>()).await?;
                    self.reload_units(scope).await
                })
                .await
            })
            .await;
        let ids = settled.into_iter().chain(restored.passed.iter().map(|item| item.journal.id.clone())).collect::<Vec<_>>();
        let started = self
            .each(restored.passed, async |item, supervisor| {
                let id = &item.journal.id;
                let returned = match (supervisor, item.undo()) {
                    (Some(supervisor), Undo::Start) => supervisor.start(&id.name).await,
                    (Some(supervisor), Undo::Reload(reload, within)) => supervisor.reload(&id.name, reload, within).await,
                    (Some(_), Undo::Keep | Undo::Retire) | (None, _) => Ok(()),
                };
                returned.map_err(|source| ServiceError::NotRestored { service: id.clone(), source: source.into() })
            })
            .await;
        let forgotten = if is_disconnected(&started.failures) { Vec::new() } else { manager.forget(&ids).await };
        restored.failures.into_iter().chain(started.failures).chain(forgotten).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub async fn reconcile(&self, prefix: &str, services: &[Service], is_selected: impl Fn(&ServiceId) -> bool, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let group = Group { manager: self, prefix, is_selected: &is_selected, bound };
        match group.reconcile(services).await {
            Err(errors) if errors.iter().any(ServiceError::is_connection_lost) => {
                let recovering = async {
                    let manager = Self { machine: self.machine.reconnect().await.map_err(ServiceError::from)?, ..self.clone() };
                    Group { manager: &manager, ..group }.recover().await
                };
                let left = recovering.await.err().into_iter().flatten();
                NEVec::try_from_vec(errors.into_iter().chain(left).collect()).map_or(Ok(()), Err)
            }
            reconciled => reconciled,
        }
    }

    pub async fn recover(&self, prefix: &str, is_selected: impl Fn(&ServiceId) -> bool, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        Group { manager: self, prefix, is_selected: &is_selected, bound }.recover().await
    }

    // --- [STEPS]

    async fn upload(&self, id: &ServiceId, work: Work<'_>) -> Result<(), ServiceError> {
        let Work::Update(Update { program: Some(Upload { source, destination }), .. }) = work else { return Ok(()) };
        let staged = self.staged_program(id).join(destination.file_name().unwrap_or_default());
        self.write(id.scope, vec![Placement { path: staged, content: Content::File { source: Source::File(source.clone()), mode: 0o755, .. } }]).await
    }

    async fn record(&self, scope: Scope, items: &[Changing<'_>]) -> Result<(), ServiceError> {
        let placements = items.iter().map(|item| self.recorded(&item.journal)).flatten_ok().collect::<Result<_, _>>()?;
        let locks = items.iter().find(|item| !item.work.files().is_empty()).map_or_default(|_| self.record_locks(scope));
        self.while_locked(locks, self.write(scope, placements).boxed_local()).await
    }

    fn placements(&self, id: &ServiceId, work: Work<'_>) -> Vec<Placement> {
        let kinds = self.owned_paths(id);
        let Work::Update(Update { units, superseded, program, .. }) = work else { return kinds.into_keys().map(|path| Placement { path, content: Content::Absent }).collect() };
        let written = units.iter().map(|(path, unit)| {
            let content = match (unit, kinds.get(path)) {
                (Entry::Link(target), _) => Content::Link(target.clone()),
                (Entry::File(bytes), Some(FileKind::Plist | FileKind::Env | FileKind::Record)) => Content::file(bytes.clone(), 0o600),
                (Entry::File(bytes), _) => Content::file(bytes.clone(), 0o644),
            };
            (path.clone(), content)
        });
        let absent = kinds.iter().filter(|(path, kind)| **kind != FileKind::Programs || superseded.contains(*path)).map(|(path, _)| (path.clone(), Content::Absent));
        let uploaded = program.as_ref().map(|_| (self.program_directory(id), Content::Copy(self.staged_program(id))));
        absent.chain(written).chain(uploaded).collect::<BTreeMap<_, _>>().into_iter().map(Placement::from).collect()
    }

    async fn launch(&self, Changing { id, launch, .. }: &Changing<'_>, supervisor: Option<&dyn Supervisor>) -> Result<(), ServiceError> {
        let Some(supervisor) = supervisor else {
            tracing::warn!(service = id.name, reason = %self.offline(id.scope), "changed on disk alone");
            return Ok(());
        };
        match launch {
            Launch::None | Launch::Reload { .. } => (),
            Launch::Start { .. } => supervisor.start(&id.name).await?,
            Launch::Restart { .. } => supervisor.restart(&id.name).await?,
        }
        let waiting = launch.readiness().map(|readiness| wait_until_ready_or_exit(supervisor.ended(&id.name), &self.machine, id.scope, &id.name, readiness));
        OptionFuture::from(waiting).await.transpose()?;
        let Launch::Reload { pid, .. } = launch else { return Ok(()) };
        match supervisor.status(&id.name).await?.process {
            ProcessState::Running { pid: running } if running == *pid => Ok(()),
            process => Err(ServiceError::ReloadEnded { service: id.name.clone(), process }),
        }
    }
}

impl Change {
    fn admit(&self, blocked: &BTreeSet<String>) -> Option<(&ServiceId, Result<Work<'_>, ServiceError>)> {
        let id = &self.service;
        let work = match (NEVec::try_from_vec(self.after.intersection(blocked).cloned().collect()), &self.action) {
            _ if blocked.contains(&id.name) => return None,
            (Some(dependencies), _) => Err(ServiceError::FailedDependencies { service: id.name.clone(), dependencies }),
            (None, Action::Overridden(paths)) => Err(ServiceError::Overridden { service: id.clone(), paths: paths.clone() }),
            (None, Action::Unchanged(_)) => return None,
            (None, Action::Update(update)) => Ok(Work::Update(update)),
            (None, Action::Remove(removal)) => Ok(Work::Remove(removal)),
        };
        Some((id, work))
    }
}

impl Group<'_> {
    // --- [RECOVERY]

    async fn unfinished_scopes(&self) -> Result<BTreeSet<Scope>, ServiceError> { Ok(self.stages(&Scope::ALL.into()).await?.into_keys().map(|id| id.scope).collect()) }

    async fn recover(&self) -> Result<(), NEVec<ServiceError>> {
        let scopes = self.unfinished_scopes().await?;
        if scopes.is_empty() {
            return Ok(());
        }
        self.while_locked(&scopes, async { raised(self.resume(&scopes).await?) }.boxed_local()).await
    }

    async fn resume(&self, scopes: &BTreeSet<Scope>) -> Result<Vec<Failure>, ServiceError> {
        let stages = self.stages(scopes).await?;
        if stages.is_empty() {
            return Ok(Vec::new());
        }
        let transaction = Transaction::open(*self, &stages.keys().map(|id| id.scope).collect()).await?;
        let judging = stages.iter().map(async |(id, bytes)| {
            let is_complete = match self.manager.stage(id, bytes) {
                Ok(stage) => transaction.is_complete(id, &stage).await?,
                Err(_) => false,
            };
            Ok::<_, ServiceError>((!is_complete).then(|| id.name.clone()))
        });
        let unfinished = stream::iter(judging).buffer_unordered(self.bound.get()).filter_map(async |judged| judged.transpose()).try_collect::<BTreeSet<_>>().await?;
        let (open, complete) = stages.into_iter().partition::<BTreeMap<_, _>, _>(|(id, _)| unfinished.contains(&id.name));
        let forgotten = self.manager.forget(complete.keys()).await;
        Ok(iter::chain(forgotten, transaction.revert(open).await).collect())
    }

    // --- [APPLICATION]

    async fn reconcile(&self, services: &[Service]) -> Result<(), NEVec<ServiceError>> {
        let mut scopes = match self.unfinished_scopes().await? {
            finished if finished.is_empty() => Some(self.observed_plan(services).await?).filter(|plan| plan.changes().next().is_some()).map(|plan| plan.scopes()),
            unfinished => Some(unfinished),
        };
        while let Some(locked) = scopes {
            scopes = self.while_locked(&locked, self.converge(services, &locked).boxed_local()).await?;
        }
        Ok(())
    }

    async fn observed_plan(&self, services: &[Service]) -> Result<Plan, NEVec<ServiceError>> { self.plan(services, &self.manager.observe(self.prefix, services).await?) }

    async fn converge(&self, services: &[Service], scopes: &BTreeSet<Scope>) -> Result<Option<BTreeSet<Scope>>, NEVec<ServiceError>> {
        let recovered = self.resume(scopes).await?;
        let plan = self.observed_plan(services).await?;
        let needed = &plan.scopes() | scopes;
        if needed != *scopes {
            return Ok(Some(needed));
        }
        let transaction = Transaction::open(*self, scopes).await?;
        let unfinished = plan.interrupted().map(|id| id.name.clone()).collect::<BTreeSet<_>>();
        let changing = plan.effective().map(|id| id.name.clone()).filter(|name| !unfinished.contains(name)).collect::<BTreeSet<_>>();
        let left = recovered.into_iter().filter(|failure| !failure.services.is_subset(&changing)).collect::<Vec<_>>();
        let applying = stream::iter(plan.stages()).map(Ok).try_fold((unfinished, left), async |(blocked, failures), stage| {
            let stage_failures = transaction.change(&plan, stage, &blocked).await;
            let is_ended = is_disconnected(&stage_failures);
            let failed = stage_failures.iter().flat_map(|failure| &failure.services).cloned();
            let progress = (blocked.into_iter().chain(failed).collect::<BTreeSet<_>>(), failures.into_iter().chain(stage_failures).collect::<Vec<_>>());
            if is_ended { Err(progress) } else { Ok(progress) }
        });
        let (_, failures) = applying.await.unwrap_or_else(|progress| progress);
        raised(failures).map(|()| None)
    }

    async fn while_locked<T: 'static>(&self, scopes: &BTreeSet<Scope>, work: LocalBoxFuture<'_, Result<T, NEVec<ServiceError>>>) -> Result<T, NEVec<ServiceError>> {
        let locks = scopes.iter().map(|&scope| (scope, self.manager.state_path(&ServiceId::new(self.prefix.to_owned(), scope), "lock"))).collect();
        self.manager.while_locked(locks, work).await
    }
}

fn is_disconnected(failures: &[Failure]) -> bool { failures.iter().any(|failure| failure.error.is_connection_lost()) }

fn raised(failures: Vec<Failure>) -> Result<(), NEVec<ServiceError>> { NEVec::try_from_vec(failures.into_iter().map(|failure| failure.error).collect()).map_or(Ok(()), Err) }
