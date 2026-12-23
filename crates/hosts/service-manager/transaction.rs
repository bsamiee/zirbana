use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use validated::Validated;
use zirbana_machine::files::WriteOptions;

use crate::errors::ServiceError;
use crate::manager::{Manager, ServiceManager};
use crate::plan::{Action, Change, Lingering, Plan, ServiceChange};
use crate::readiness::wait;
use crate::service::{FileKind, Scope, ServiceId, Start, grouped};
use crate::status::{ActiveState, ProcessState, ServiceStatus};
use crate::{launchd, systemd};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
enum Stage {
    Preparing,
    Applying,
    Applied,
}

#[derive(Deserialize, Serialize)]
struct Unit {
    active: bool,
    timer: bool,
    paths: BTreeSet<PathBuf>,
}

#[derive(Deserialize, Serialize)]
struct Journal {
    name: String,
    stage: Stage,
    units: BTreeMap<Scope, Unit>,
}

#[derive(Clone, Copy)]
enum Backup {
    Take,
    Restore,
    Delete,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLAN]

impl ServiceManager {
    pub async fn apply(&self, plan: &Plan, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let interrupted = plan.interrupted.iter().map(|journal| ServiceError::Interrupted { journal: journal.clone() }).collect();
        NEVec::try_from_vec(interrupted).map_or(Ok(()), Err)?;
        let lingers = plan.stages.iter().flatten().any(|service| !matches!(service.lingering, Lingering::Unneeded) && !is_overridden(&service.changes));
        let lingering = OptionFuture::from(lingers.then(|| systemd::manager::ensure_linger(self))).await.transpose();
        let unavailable = lingering.is_err();
        let mut failed = BTreeSet::new();
        let mut failures = lingering.err().into_iter().collect::<Vec<_>>();
        for stage in &plan.stages {
            let reconcile = async |service| self.reconcile_service(&failed, unavailable, service).await;
            let outcomes = match self.manager {
                Manager::Launchd => stream::iter(stage).map(reconcile).buffered(bound.get()).collect::<Vec<_>>().await,
                Manager::Systemd => {
                    let queues = grouped::<_, _, Vec<_>>(stage.iter().map(|service| (sole_scope(service), [service])));
                    let (alone, both): (Vec<_>, Vec<_>) = queues.into_iter().partition(|(scope, _)| scope.is_some());
                    stream::iter(alone)
                        .map(async |(_, services)| stream::iter(services).then(reconcile).collect::<Vec<_>>().await)
                        .buffered(bound.get())
                        .flat_map(stream::iter)
                        .chain(stream::iter(both.into_iter().flat_map(|(_, services)| services)).then(reconcile))
                        .collect::<Vec<_>>()
                        .await
                }
            };
            outcomes.into_iter().filter_map(Result::err).for_each(|(name, errors)| {
                failed.insert(name);
                failures.extend(errors);
            });
        }
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)
    }

    async fn reconcile_service(&self, failed: &BTreeSet<String>, unavailable: bool, service: &ServiceChange) -> Result<(), (String, NEVec<ServiceError>)> {
        let ServiceChange { name, changes, after, before, lingering } = service;
        let dependencies = after.iter().filter(|dependency| failed.contains(*dependency)).cloned().collect();
        let result = match (NEVec::try_from_vec(dependencies), unavailable, *lingering, is_overridden(changes)) {
            (Some(dependencies), ..) => Err(NEVec::new(ServiceError::FailedDependencies { service: name.clone(), dependencies })),
            (None, true, Lingering::Online | Lingering::Offline { .. }, false) => Err(NEVec::new(ServiceError::Lingering { service: name.clone() })),
            (None, false, Lingering::Offline { changed }, false) => match self.status(Scope::User, name).await {
                Ok(live) => {
                    let id = ServiceId::new(name.clone(), Scope::User);
                    let cleared = changes.iter().any(|change| change.service == id && matches!(change.action, Action::Remove(_)));
                    let restarts = live.is_active() && (changed || live.needs_reload) && !cleared;
                    let before = before.iter().map(|(known, status)| (known.clone(), status.clone())).chain([(id.clone(), live)]).collect();
                    let restarted = restarts.then(|| changes.iter().map(|change| change.as_restart(&id)).collect::<Vec<_>>());
                    self.reconcile(name, restarted.as_deref().unwrap_or(changes), &before).await
                }
                Err(error) => Err(NEVec::new(error)),
            },
            (None, ..) => self.reconcile(name, changes, before).await,
        };
        result.map_err(|errors| (name.clone(), errors))
    }
}

fn sole_scope(service: &ServiceChange) -> Option<Scope> {
    let touched = service.changes.iter().filter(|change| !matches!(change.action, Action::Unchanged | Action::Overridden(_))).map(|change| change.service.scope).collect::<BTreeSet<_>>();
    match (touched.first(), touched.last()) {
        (Some(first), Some(last)) if first == last => Some(*first),
        _ => None,
    }
}

fn is_overridden(changes: &[Change]) -> bool { changes.iter().any(|change| change.overridden().is_some()) }

// --- [CHANGE]

impl ServiceManager {
    pub async fn apply_change(&self, change: &Change) -> Result<(), ServiceError> {
        change.overridden().map_or(Ok(()), Err)?;
        let ServiceId { name, scope } = &change.service;
        if matches!(change.action, Action::Unchanged) {
            return Ok(());
        }
        let installs = matches!(change.action, Action::Start(_) | Action::Restart(_) | Action::Install(_));
        let timer = change.paths().any(|path| FileKind::of(path) == Some(FileKind::Timer));
        let (before, woke) = match (self.manager, timer) {
            (Manager::Launchd, _) => (Some(self.status(*scope, name).await?), false),
            (Manager::Systemd, true) => {
                OptionFuture::from((installs && *scope == Scope::User).then(|| systemd::manager::ensure_linger(self))).await.transpose()?;
                let status = systemd::manager::schedule(self, *scope, name).await?.map(|schedule| ServiceStatus {
                    process: schedule.last_run,
                    active: Some(if schedule.active { ActiveState::Active } else { ActiveState::Inactive }),
                    ..ServiceStatus::default()
                });
                (status, false)
            }
            (Manager::Systemd, false) => {
                let online = systemd::manager::is_running(self, *scope).await?;
                let wakes = !online && *scope == Scope::User && matches!(change.action, Action::Start(_) | Action::Restart(_));
                OptionFuture::from(wakes.then(|| systemd::manager::ensure_linger(self))).await.transpose()?;
                let reads = online || (wakes && systemd::manager::is_running(self, *scope).await?);
                (OptionFuture::from(reads.then(|| self.status(*scope, name))).await.transpose()?, wakes)
            }
        };
        let change = if woke && before.as_ref().is_some_and(ServiceStatus::is_active) { change.as_restart(&change.service) } else { change.clone() };
        let before = before.map(|status| (change.service.clone(), status)).into_iter().collect();
        self.reconcile(name, core::slice::from_ref(&change), &before).await.map_err(|failures| match <[ServiceError; 1]>::try_from(Vec::from(failures)) {
            Ok([only]) => only,
            Err(several) => NEVec::try_from_vec(several).map_or_else(|| ServiceError::Interrupted { journal: self.journal(&change.service) }, |all| ServiceError::Several { failures: all }),
        })
    }

    async fn enact(&self, change: &Change) -> Result<(), ServiceError> {
        match self.manager {
            Manager::Launchd => launchd::apply(self, change).await?,
            Manager::Systemd => systemd::apply(self, change).await?,
        }
        match &change.readiness {
            Some(readiness) => wait(&self.machine, change.service.scope, &change.service.name, readiness).await,
            None => Ok(()),
        }
    }

    pub(crate) async fn install(&self, change: &Change, files: &BTreeMap<PathBuf, crate::service::File>) -> Result<(), ServiceError> {
        let options = WriteOptions { mode: 0o755, privilege: change.service.scope.into(), create_new: false };
        OptionFuture::from(change.upload.as_ref().map(|(copy, source)| self.machine.upload(source, copy, options))).await.transpose()?;
        self.write(&change.service, files).await?;
        let stale = change.upload.is_none().then(|| self.uploads(&change.service));
        Ok(self.machine.remove(stale, change.service.scope.into()).await?)
    }
}

// --- [JOURNAL]

impl ServiceManager {
    async fn reconcile(&self, name: &str, changes: &[Change], loaded: &BTreeMap<ServiceId, ServiceStatus>) -> Result<(), NEVec<ServiceError>> {
        changes.iter().find_map(Change::overridden).map_or(Ok(()), Err)?;
        let affected = changes.iter().filter(|change| !matches!(change.action, Action::Unchanged | Action::Overridden(_))).map(|change| (change.service.scope, change.paths().cloned()));
        let units = grouped::<_, _, BTreeSet<_>>(affected)
            .into_iter()
            .map(|(scope, stated)| {
                let id = ServiceId::new(name.to_owned(), scope);
                let active = loaded.get(&id).is_some_and(|status| match (status.active, self.manager) {
                    (Some(_), _) => status.is_active(),
                    (None, Manager::Launchd) => status.process != ProcessState::NotLoaded,
                    (None, Manager::Systemd) => matches!(status.process, ProcessState::Running { .. }),
                });
                let timer = stated.iter().any(|path| FileKind::of(path) == Some(FileKind::Timer));
                let extras = match (self.manager, timer) {
                    (Manager::Systemd, true) => systemd::timer_paths(self, &id).into_iter().chain([self.environment_path(&id)]).collect(),
                    (Manager::Systemd, false) => vec![systemd::enabled_link(self, &id)],
                    (Manager::Launchd, _) => Vec::new(),
                };
                let paths = stated.into_iter().chain(extras).chain([self.uploads(&id)]).collect();
                (scope, Unit { active, timer, paths })
            })
            .collect::<BTreeMap<_, _>>();
        let Some((&owner, _)) = units.last_key_value() else { return Ok(()) };
        let file = self.journal(&ServiceId::new(name.to_owned(), owner));
        let mut journal = Journal { name: name.to_owned(), stage: Stage::Preparing, units };
        self.check(&journal, &file, owner)?;
        self.record(&journal, &file, owner).await?;
        let outcome = async {
            for (&scope, Unit { paths, .. }) in &journal.units {
                self.back_up(Backup::Take, scope, owner, paths).await?;
            }
            journal.stage = Stage::Applying;
            self.record(&journal, &file, owner).await?;
            for change in changes {
                self.enact(change).await?;
            }
            journal.stage = Stage::Applied;
            self.record(&journal, &file, owner).await
        }
        .await
        .map_err(NEVec::new);
        let recovery = match &outcome {
            Err(errors) if is_connection_lost(errors) => self.settle_reconnected(&file, owner).await,
            result => {
                let settled = match result {
                    Ok(()) => self.settle(&journal, &file, owner).await.map(|()| true),
                    Err(_) => self.settle_recorded(&file, owner).await,
                };
                match settled {
                    Err(errors) if is_connection_lost(&errors) => self.settle_reconnected(&file, owner).await,
                    settled => settled,
                }
            }
        };
        match (outcome, recovery) {
            (_, Ok(true)) => Ok(()),
            (result, Ok(false)) => result,
            (Ok(()), Err(errors)) => Err(errors),
            (Err(mut first), Err(other)) => {
                first.extend(other);
                Err(first)
            }
        }
    }

    async fn settle_reconnected(&self, file: &Path, owner: Scope) -> Result<bool, NEVec<ServiceError>> {
        let machine = self.machine.reconnect().await.map_err(ServiceError::from)?;
        Self { machine, ..self.clone() }.settle_recorded(file, owner).await
    }

    async fn settle_recorded(&self, file: &Path, owner: Scope) -> Result<bool, NEVec<ServiceError>> {
        match self.machine.read(file, owner.into()).await.map_err(ServiceError::from)? {
            Some(bytes) => {
                let journal = self.decode(file, &bytes, owner)?;
                self.settle(&journal, file, owner).await?;
                Ok(journal.stage == Stage::Applied)
            }
            None => Ok(false),
        }
    }

    async fn settle(&self, journal: &Journal, file: &Path, owner: Scope) -> Result<(), NEVec<ServiceError>> {
        let backups = async |step: Backup| each(&journal.units, async |scope, unit| self.back_up(step, scope, owner, &unit.paths).await).await;
        match journal.stage {
            Stage::Applying => {
                each(&journal.units, async |scope, unit| {
                    let id = ServiceId::new(journal.name.clone(), scope);
                    match self.manager {
                        Manager::Launchd => launchd::launchctl::stop(self, &id).await,
                        Manager::Systemd => systemd::stop(self, &id, unit.timer).await,
                    }
                })
                .await?;
                backups(Backup::Restore).await?;
                each(&journal.units, async |scope, unit| {
                    let id = ServiceId::new(journal.name.clone(), scope);
                    match self.manager {
                        Manager::Launchd => {
                            let list = unit.paths.iter().find(|path| FileKind::of(path) == Some(FileKind::PropertyList)).filter(|_| unit.active);
                            OptionFuture::from(list.map(|list| launchd::launchctl::resume(self, scope, list))).await.transpose().map(drop)
                        }
                        Manager::Systemd => systemd::resume(self, &id, unit.timer, unit.active).await,
                    }
                })
                .await?;
            }
            Stage::Preparing | Stage::Applied => backups(Backup::Delete).await?,
        }
        self.machine.remove([file], owner.into()).await.map_err(|error| NEVec::new(error.into()))
    }

    async fn back_up(&self, step: Backup, scope: Scope, owner: Scope, files: &BTreeSet<PathBuf>) -> Result<(), ServiceError> {
        let operation = match step {
            Backup::Take =>
                r#"
                mkdir -p -- "${path%/*}"
                mkdir -- "$backup"
                if test -e "$path" || test -L "$path"; then
                    case $(uname -s) in
                        Linux) cp -al -- "$path" "$backup/previous";;
                        *) cp -a -- "$path" "$backup/previous";;
                    esac
                else
                    touch -- "$backup/absent"
                fi"#,
            Backup::Restore =>
                r#"
                if test -e "$backup/previous" || test -L "$backup/previous"; then
                    rm -rf -- "$path"
                    mv -- "$backup/previous" "$path"
                    rmdir -- "$backup"
                elif test -e "$backup/absent"; then
                    rm -rf -- "$path" "$backup"
                elif test -d "$backup"; then
                    rmdir -- "$backup"
                fi"#,
            Backup::Delete => r#"rm -rf -- "$backup""#,
        };
        let script = format!(
            r#"set -e
            owner=$1
            shift
            for path do
                backup="${{path%/*}}/.${{path##*/}}.pending.$owner"
                {operation}
            done"#
        );
        let owner = owner.to_string();
        let command = ["sh", "-c", &script, "sh", &owner].map(OsStr::new).into_iter().chain(files.iter().map(|path| path.as_os_str()));
        Ok(self.machine.exec(command, &[], scope.into()).await.map(drop)?)
    }

    fn journal(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).state.join(format!(".{name}.journal")) }

    async fn record(&self, journal: &Journal, file: &Path, owner: Scope) -> Result<(), ServiceError> {
        let bytes = serde_json::to_vec(journal).map_err(|source| ServiceError::Encode { subject: file.display().to_string(), source: Box::new(source) })?;
        let options = WriteOptions { mode: 0o600, privilege: owner.into(), create_new: journal.stage == Stage::Preparing };
        self.machine.write(file, bytes, options).await.map_err(|error| if error.is_existing_file() { ServiceError::Interrupted { journal: file.to_owned() } } else { error.into() })
    }

    fn decode(&self, file: &Path, bytes: &[u8], owner: Scope) -> Result<Journal, ServiceError> {
        let journal = self.machine.decode::<Journal>(&format!("journal `{}`", file.display()), bytes)?;
        self.check(&journal, file, owner)?;
        Ok(journal)
    }

    fn check(&self, journal: &Journal, file: &Path, owner: Scope) -> Result<(), ServiceError> {
        let foreign = |path: &Path| ServiceError::ForeignJournal { path: path.to_owned() };
        let named = journal.name.split('.').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'@')));
        (named && self.journal(&ServiceId::new(journal.name.clone(), owner)) == file).ok_or_else(|| foreign(file))?;
        journal.units.last_key_value().is_some_and(|(&scope, _)| scope == owner).ok_or_else(|| foreign(file))?;
        journal.units.iter().try_for_each(|(&scope, unit)| {
            let id = ServiceId::new(journal.name.clone(), scope);
            let expected = match self.manager {
                Manager::Systemd => [self.uploads(&id), self.environment_path(&id), systemd::drop_ins(self, &id), systemd::enabled_link(self, &id)]
                    .into_iter()
                    .chain(systemd::timer_paths(self, &id))
                    .collect::<BTreeSet<_>>(),
                Manager::Launchd => [self.uploads(&id), self.unit_path(&id, Start::Manual), self.unit_path(&id, Start::Login)].into(),
            };
            unit.paths.iter().find(|path| !expected.contains(*path)).map_or(Ok(()), |path| Err(foreign(path)))
        })
    }
}

async fn each(units: &BTreeMap<Scope, Unit>, step: impl AsyncFn(Scope, &Unit) -> Result<(), ServiceError>) -> Result<(), NEVec<ServiceError>> {
    stream::iter(units).then(async |(&scope, unit)| step(scope, unit).await).collect::<Vec<_>>().await.into_iter().collect::<Validated<(), _>>().ok()
}

fn is_connection_lost(errors: &NEVec<ServiceError>) -> bool { errors.iter().any(|error| matches!(error, ServiceError::Machine(source) if source.is_connection_lost())) }

// --- [RECOVERY]

async fn journals(manager: &ServiceManager, prefix: &str) -> Result<impl Iterator<Item = (PathBuf, Vec<u8>, Scope)>, NEVec<ServiceError>> {
    let prefix = format!(".{prefix}");
    let read = async |scope| manager.read_folder(scope, &manager.folders(scope).state, &prefix).await.map(|files| files.into_iter().map(move |(path, bytes)| (path, bytes, scope)));
    let (user, system) = futures::future::join(read(Scope::User), read(Scope::System)).await;
    Ok(Validated::from(user).map2(Validated::from(system), core::iter::chain).ok()?.filter(|(file, ..)| file.extension() == Some(OsStr::new("journal"))))
}

pub(crate) async fn interrupted(manager: &ServiceManager, prefix: &str) -> Result<BTreeSet<PathBuf>, NEVec<ServiceError>> { Ok(journals(manager, prefix).await?.map(|(path, ..)| path).collect()) }

pub(crate) async fn recover(manager: &ServiceManager, prefix: &str, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
    let parallel = match manager.manager {
        Manager::Systemd => 1,
        Manager::Launchd => bound.get(),
    };
    let failed = stream::iter(journals(manager, prefix).await?)
        .map(async |(file, bytes, owner)| manager.settle(&manager.decode(&file, &bytes, owner)?, &file, owner).await)
        .buffered(parallel)
        .filter_map(async |result| result.err())
        .flat_map(stream::iter)
        .collect::<Vec<_>>()
        .await;
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}
