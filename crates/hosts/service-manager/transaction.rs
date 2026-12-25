use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::{LocalBoxFuture, OptionFuture, join_all};
use futures::{FutureExt, StreamExt, stream};
use itertools::{Itertools, iproduct};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana_machine::files::{Content, Entry, Placement};

use crate::errors::ServiceError;
use crate::manager::{Control, ServiceManager, Supervisor};
use crate::plan::{Action, Change, Plan, interruption};
use crate::readiness::wait_unless;
use crate::service::{FileKind, Service, ServiceId, grouped};
use crate::supervision::{Field, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Serialize)]
struct Journal {
    id: ServiceId,
    active: bool,
    enabled: Option<bool>,
    paths: Vec<PathBuf>,
}

struct Transaction<'manager> {
    manager: &'manager ServiceManager,
    supervisors: BTreeMap<Scope, Option<Box<dyn Supervisor + 'manager>>>,
    bound: NonZero<usize>,
    live: Vec<Journal>,
    failed: BTreeSet<String>,
    errors: Vec<ServiceError>,
}

// --- [STEPS]

impl<'manager> Transaction<'manager> {
    async fn open(manager: &'manager ServiceManager, scopes: &BTreeSet<Scope>, bound: NonZero<usize>) -> Result<Self, ServiceError> {
        let connected = join_all(scopes.iter().map(|&scope| manager.connect(scope, scope.into()))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(Self { manager, supervisors: iter::zip(scopes.iter().copied(), connected).collect(), bound, live: Vec::new(), failed: BTreeSet::new(), errors: Vec::new() })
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

    async fn observe(&mut self, ids: BTreeSet<&ServiceId>) {
        let observing = ids.into_iter().map(async |id| {
            let status = OptionFuture::from(self.supervisor(id.scope).map(|supervisor| supervisor.status(&id.name))).await.transpose();
            let status = status.map_err(|error| (vec![id.name.clone()], error))?.unwrap_or_default();
            let paths = self.manager.owned_paths(id).into_iter().chain([self.manager.uploads(id)]).collect();
            Ok::<_, (Vec<String>, ServiceError)>(Journal { id: id.clone(), active: status.is_active(), enabled: status.enabled, paths })
        });
        let (live, failures): (Vec<_>, Vec<_>) = join_all(observing).await.into_iter().partition_result();
        self.live = live;
        self.fail(failures);
    }

    async fn each(&mut self, work: impl AsyncFn(&Journal, Option<&dyn Supervisor>) -> Result<(), ServiceError>) {
        let outcomes = stream::iter(&self.live).map(async |unit| work(unit, self.supervisor(unit.id.scope)).await.map_err(|error| (vec![unit.id.name.clone()], error)));
        let failures = outcomes.buffer_unordered(self.bound.get()).filter_map(async |outcome| outcome.err()).collect::<Vec<_>>().await;
        self.fail(failures);
    }

    async fn place(&mut self, placements: impl Fn(&Journal) -> Result<Vec<Placement>, ServiceError>) {
        let Self { manager, bound, .. } = *self;
        let attempt = async |scope: Scope, units: &[&Journal]| {
            let stated = units.iter().map(|unit| placements(unit)).collect::<Result<Vec<_>, ServiceError>>()?;
            manager.machine.place(stated.into_iter().flatten().collect(), scope.into()).await.map_err(ServiceError::from)
        };
        let scopes = grouped::<_, _, Vec<_>>(self.live.iter().map(|unit| (unit.id.scope, [unit])));
        let placing = scopes.into_iter().map(async |(scope, units)| {
            let together = attempt(scope, &units).await;
            match together {
                Ok(()) => Vec::new(),
                Err(error) if units.len() == 1 || error.is_connection_lost() => vec![(units.iter().map(|unit| unit.id.name.clone()).collect::<Vec<_>>(), error)],
                Err(_) => {
                    let alone = stream::iter(units).map(async |unit| attempt(scope, &[unit]).await.map_err(|error| (vec![unit.id.name.clone()], error)));
                    alone.buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).collect::<Vec<_>>().await
                }
            }
        });
        let failures = join_all(placing).await;
        self.fail(failures.into_iter().flatten());
    }

    async fn reload(&mut self) {
        let scopes = grouped::<_, _, Vec<_>>(self.live.iter().map(|unit| (unit.id.scope, [unit.id.name.clone()])));
        let reloading = scopes.into_iter().map(async |(scope, names)| {
            let reloaded = OptionFuture::from(self.supervisor(scope).map(Supervisor::reload)).await.transpose();
            reloaded.map_err(|error| (names, error))
        });
        let failures = join_all(reloading).await.into_iter().filter_map(Result::err).collect::<Vec<_>>();
        self.fail(failures);
    }
}

// --- [SEQUENCES]

impl Transaction<'_> {
    async fn change(&mut self, stage: &[Change]) -> BTreeSet<ServiceId> {
        let Self { manager, .. } = *self;
        let named = |is_named: fn(&Action) -> bool| stage.iter().filter(move |change| is_named(&change.action)).map(|change| change.service.clone()).collect::<BTreeSet<_>>();
        let retired = &named(|action| matches!(action, Action::Remove(_))) - &named(|action| matches!(action, Action::Restart(_)));
        self.place(|unit| manager.recorded(unit)).await;
        self.each(async |Journal { id, .. }, _| {
            let upload = stage.iter().filter(|change| change.service == *id).find_map(|change| change.upload.as_ref());
            let uploading = upload.map(async |(copy, source)| {
                let staged = manager.staged(id).join(copy.strip_prefix(manager.uploads(id)).unwrap_or(copy));
                manager.machine.upload(source, &staged, 0o755, id.scope.into()).await
            });
            Ok(OptionFuture::from(uploading).await.transpose().map(drop)?)
        })
        .await;
        let stopped = &self.ids() & &retired;
        self.each(async |Journal { id, .. }, supervisor| {
            let stopping = supervisor.filter(|_| retired.contains(id)).map(|supervisor| supervisor.stop(&id.name, true));
            OptionFuture::from(stopping).await.transpose().map(drop)
        })
        .await;
        self.place(|unit| Ok(manager.placements(unit, stage))).await;
        self.reload().await;
        let started = self.ids();
        self.each(async |Journal { id, .. }, supervisor| {
            let start = stage.iter().filter(|change| change.service == *id).find_map(|change| match change.action {
                Action::Start(_) => Some((false, &change.readiness)),
                Action::Restart(_) => Some((true, &change.readiness)),
                Action::Install(_) | Action::Unchanged | Action::Remove(_) | Action::Overridden(_) => None,
            });
            let starting = supervisor.zip(start).map(async |(native, (restart, readiness))| {
                native.start(&id.name, restart).await?;
                OptionFuture::from(readiness.as_ref().map(|readiness| wait_unless(native.ended(&id.name), &manager.machine, id.scope, &id.name, readiness))).await.transpose()
            });
            OptionFuture::from(starting).await.transpose().map(drop)
        })
        .await;
        &stopped | &started
    }

    async fn revert(&mut self, touched: &BTreeSet<ServiceId>) {
        let Self { manager, .. } = *self;
        self.each(async |Journal { id, active, .. }, supervisor| {
            let stopping = supervisor.filter(|_| touched.contains(id)).map(|supervisor| supervisor.stop(&id.name, !active));
            OptionFuture::from(stopping).await.transpose().map(drop)
        })
        .await;
        self.place(|unit| Ok(manager.copies(unit).map(|(path, copy)| Placement { path: path.clone(), content: Content::Copy(copy) }).collect())).await;
        self.reload().await;
        self.each(async |Journal { id, active, enabled, .. }, supervisor| {
            let returning = supervisor.filter(|_| touched.contains(id)).map(async |native| {
                OptionFuture::from(active.then(|| native.start(&id.name, false))).await.transpose()?;
                let is_reenabled = *enabled == Some(false) && native.status(&id.name).await?.enabled != Some(false);
                OptionFuture::from(is_reenabled.then(|| native.control(&id.name, Control::Disable))).await.transpose()
            });
            OptionFuture::from(returning).await.transpose().map(drop)
        })
        .await;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHANGES]

impl ServiceManager {
    pub async fn apply(&self, plan: &Plan, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let scopes = plan.stages().flatten().filter(|change| change.is_effective()).map(|change| change.service.scope).collect();
        let work = async {
            self.uninterrupted(plan).await?;
            let mut transaction = Transaction::open(self, &scopes, bound).await?;
            let mut stages = plan.stages.iter();
            while !transaction.errors.iter().any(ServiceError::is_connection_lost)
                && let Some(stage) = stages.next()
            {
                let refused = stage.iter().filter_map(|change| Some((vec![change.service.name.clone()], self.refusal(plan, change, &transaction.failed)?))).unique_by(|(name, _)| name.clone());
                let refused = refused.collect::<Vec<_>>();
                transaction.fail(refused);
                let accepted = stage.iter().filter(|change| change.is_effective() && !transaction.failed.contains(&change.service.name)).map(|change| &change.service).collect();
                transaction.observe(accepted).await;
                let recorded = transaction.ids();
                let touched = transaction.change(stage).await;
                let (undone, done) = recorded.into_iter().partition::<BTreeSet<_>, _>(|id| transaction.failed.contains(&id.name));
                transaction.errors.extend(self.settle(&done, &undone, &touched, bound).await);
            }
            NEVec::try_from_vec(transaction.errors).map_or(Ok(()), Err)
        };
        self.exclusive(&plan.owners, &scopes, work.boxed_local()).await
    }

    pub async fn reconcile(&self, prefix: &str, services: &[Service], bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        self.recover(prefix, bound).await?;
        let observation = self.observe(prefix, services).await?;
        self.apply(&self.plan(prefix, services, &observation)?, bound).await
    }

    fn refusal(&self, plan: &Plan, Change { service, action, .. }: &Change, failed: &BTreeSet<String>) -> Option<ServiceError> {
        let name = &service.name;
        let dependencies = plan.after.get(name).into_iter().flatten().filter(|before| failed.contains(*before)).cloned().collect();
        match (NEVec::try_from_vec(dependencies), action) {
            (Some(dependencies), _) => Some(ServiceError::FailedDependencies { service: name.clone(), dependencies }),
            (None, _) if !ServiceId::is_label(name) => Some(self.unsupported(name, Field::Text, name.clone())),
            (None, Action::Overridden(paths)) => Some(ServiceError::Overridden { service: service.clone(), paths: paths.clone() }),
            (None, _) => None,
        }
    }

    fn placements(&self, Journal { id, paths, .. }: &Journal, stage: &[Change]) -> Vec<Placement> {
        let changes = || stage.iter().filter(|change| change.service == *id);
        let files = || changes().filter_map(|change| change.action.files());
        let uploads = self.uploads(id);
        let owned = paths.iter().filter(|path| **path != uploads || files().next().is_none());
        let removed = owned.chain(changes().flat_map(|change| change.action.removed())).map(|path| (path.clone(), Content::Absent));
        let written = files().flatten().map(|(path, entry)| {
            let content = match entry {
                Entry::Link(target) => Content::Link(target.clone()),
                Entry::File(bytes) => Content::File { bytes: bytes.clone(), mode: if matches!(FileKind::of(path), Some(FileKind::Plist | FileKind::Env)) { 0o600 } else { 0o644 } },
            };
            (path.clone(), content)
        });
        let uploaded = changes().filter(|change| change.upload.is_some()).map(|_| (uploads.clone(), Content::Copy(self.staged(id))));
        removed.chain(written).chain(uploaded).collect::<BTreeMap<_, _>>().into_iter().map(|(path, content)| Placement { path, content }).collect()
    }

    async fn settle(&self, done: &BTreeSet<ServiceId>, undone: &BTreeSet<ServiceId>, touched: &BTreeSet<ServiceId>, bound: NonZero<usize>) -> Vec<ServiceError> {
        let settling = async |manager: &Self| {
            let forgotten = manager.forget(done).await;
            iter::chain(forgotten, manager.revert(undone, touched, bound).await.err().into_iter().flatten()).collect::<Vec<_>>()
        };
        match settling(self).await {
            left if left.iter().any(ServiceError::is_connection_lost) => match self.machine.reconnect().await {
                Ok(machine) => settling(&Self { machine, ..self.clone() }).await,
                Err(source) => vec![source.into()],
            },
            left => left,
        }
    }

    pub async fn recover(&self, prefix: &str, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let reading = join_all(Scope::ALL.map(|scope| self.machine.read_folders([self.folders(scope).state.as_path()], prefix, scope.into()))).await;
        let held = reading.into_iter().collect::<Result<Vec<_>, _>>().map_err(ServiceError::from)?;
        let interrupted = iter::zip(Scope::ALL, &held).flat_map(|(scope, held)| held.keys().filter_map(move |path| interruption(prefix, path)).map(move |name| ServiceId::new(name.to_owned(), scope)));
        let interrupted = interrupted.collect::<BTreeSet<_>>();
        let scopes = interrupted.iter().map(|id| id.scope).collect();
        self.exclusive(&BTreeSet::from([prefix.to_owned()]), &scopes, self.revert(&interrupted, &interrupted, bound).boxed_local()).await
    }

    async fn revert(&self, ids: &BTreeSet<ServiceId>, touched: &BTreeSet<ServiceId>, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let held = self.journals(ids).await?;
        let journals = held.iter().map(|(path, bytes)| self.machine.decode::<Journal>(&format!("journal `{}`", path.display()), bytes).map_err(ServiceError::from));
        let (live, errors): (Vec<_>, Vec<_>) = journals.partition_result();
        let scopes = live.iter().map(|unit| unit.id.scope).collect();
        let mut transaction = Transaction { live, errors, ..Transaction::open(self, &scopes, bound).await? };
        transaction.revert(touched).await;
        let returned = transaction.ids();
        let left = self.forget(ids.iter().filter(|id| returned.contains(*id) || !held.contains_key(&self.state_path(id, "journal")))).await;
        NEVec::try_from_vec(iter::chain(transaction.errors, left).collect()).map_or(Ok(()), Err)
    }

    async fn exclusive(&self, owners: &BTreeSet<String>, scopes: &BTreeSet<Scope>, work: LocalBoxFuture<'_, Result<(), NEVec<ServiceError>>>) -> Result<(), NEVec<ServiceError>> {
        let locks = iproduct!(scopes, owners).map(|(&scope, owner)| (scope, self.state_path(&ServiceId::new(owner.clone(), scope), "lock"))).collect::<Vec<_>>();
        let locked = locks.iter().rev().fold(work, |held, (scope, path)| self.machine.while_locked(path, (*scope).into(), held, |source| NEVec::new(ServiceError::from(source))).boxed_local());
        locked.await
    }
}

// --- [JOURNAL]

impl ServiceManager {
    async fn journals(&self, ids: impl IntoIterator<Item = &ServiceId>) -> Result<BTreeMap<PathBuf, Vec<u8>>, ServiceError> {
        let paths = grouped::<_, _, BTreeSet<_>>(ids.into_iter().map(|id| (id.scope, [self.state_path(id, "journal")])));
        let reading = paths.iter().map(|(&scope, paths)| self.machine.read_all(paths.iter().map(PathBuf::as_path), scope.into()));
        let held = join_all(reading).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(held.into_iter().flatten().collect())
    }

    async fn uninterrupted(&self, plan: &Plan) -> Result<(), NEVec<ServiceError>> {
        let held = self.journals(plan.stages().flatten().filter(|change| change.is_effective()).map(|change| &change.service)).await?;
        let interrupted = &plan.interrupted | &held.into_keys().collect::<BTreeSet<_>>();
        NEVec::try_from_vec(interrupted.into_iter().map(|journal| ServiceError::Interrupted { journal }).collect()).map_or(Ok(()), Err)
    }

    async fn forget(&self, ids: impl IntoIterator<Item = &ServiceId>) -> Vec<ServiceError> {
        let left = ids.into_iter().map(|id| (id.scope, [self.staged(id), self.state_path(id, "journal"), self.state_path(id, "backup")].map(|path| Placement { path, content: Content::Absent })));
        let forgetting = grouped::<_, _, Vec<_>>(left).into_iter().map(|(scope, left)| self.machine.place(left, scope.into()));
        join_all(forgetting).await.into_iter().filter_map(Result::err).map(ServiceError::from).collect()
    }

    fn staged(&self, id: &ServiceId) -> PathBuf { self.uploads(id).with_file_name(format!(".{}", id.name)) }

    fn copies<'unit>(&self, Journal { id, paths, .. }: &'unit Journal) -> impl Iterator<Item = (&'unit PathBuf, PathBuf)> {
        let backup = self.state_path(id, "backup");
        paths.iter().enumerate().map(move |(index, path)| (path, backup.join(index.to_string())))
    }

    fn recorded(&self, unit: &Journal) -> Result<Vec<Placement>, ServiceError> {
        let journal = Content::File { bytes: serde_json::to_vec(unit).map_err(std::io::Error::from)?, mode: 0o600 };
        let copies = self.copies(unit).map(|(path, copy)| Placement { path: copy, content: Content::Copy(path.clone()) });
        Ok(copies.chain([Placement { path: self.state_path(&unit.id, "journal"), content: journal }]).collect())
    }
}
