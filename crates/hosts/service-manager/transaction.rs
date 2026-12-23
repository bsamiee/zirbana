use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use validated::Validated;
use zirbana_machine::files::WriteOptions;

use crate::errors::{Field, ServiceError};
use crate::manager::ServiceManager;
use crate::plan::{Action, Change, Plan, ServiceChange};
use crate::readiness::wait;
use crate::service::{Scope, ServiceId, ServicePath, grouped, has_timer};
use crate::status::ProcessState;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
enum Stage {
    Preparing,
    Applying,
    Restored,
    Applied,
}

#[derive(Deserialize, Serialize)]
struct Unit<Placement: Ord> {
    active: bool,
    paths: BTreeSet<Placement>,
}

#[derive(Deserialize, Serialize)]
struct Journal {
    stage: Stage,
    unit: Unit<ServicePath>,
    user: Option<Unit<ServicePath>>,
}

impl Journal {
    fn units(&self, manager: &ServiceManager, name: &str, owner: Scope) -> Result<BTreeMap<Scope, Unit<PathBuf>>, ServiceError> {
        let user = self.user.as_ref().filter(|_| owner == Scope::System).map(|unit| (Scope::User, unit));
        user.into_iter()
            .chain([(owner, &self.unit)])
            .map(|(scope, unit)| {
                let id = ServiceId::new(name.to_owned(), scope);
                let mut paths = manager.service_paths(&id);
                let paths =
                    unit.paths.iter().map(|place| paths.remove(place).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("unexpected file of {id}")))).collect::<io::Result<_>>()?;
                Ok((scope, Unit { active: unit.active, paths }))
            })
            .collect()
    }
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
        let mut failed = BTreeSet::new();
        let mut failures = Vec::new();
        for stage in &plan.stages {
            let reconcile = async |service| self.reconcile_service(&failed, service).await;
            let lane = |position, service| if self.manager.native().is_serial() { sole_scope(service).map(|scope| scope as usize) } else { Some(position) };
            let lanes = grouped::<_, _, Vec<_>>(stage.iter().enumerate().map(|(position, service)| (lane(position, service), [service])));
            let (alone, both): (Vec<_>, Vec<_>) = lanes.into_iter().partition(|(place, _)| place.is_some());
            let outcomes = stream::iter(alone)
                .map(async |(_, services)| stream::iter(services).then(reconcile).collect::<Vec<_>>().await)
                .buffered(bound.get())
                .flat_map(stream::iter)
                .chain(stream::iter(both.into_iter().flat_map(|(_, services)| services)).then(reconcile))
                .collect::<Vec<_>>()
                .await;
            outcomes.into_iter().filter_map(Result::err).for_each(|(name, errors)| {
                failed.insert(name);
                failures.extend(errors);
            });
        }
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)
    }

    async fn reconcile_service(&self, failed: &BTreeSet<String>, ServiceChange { name, changes, after }: &ServiceChange) -> Result<(), (String, NEVec<ServiceError>)> {
        let dependencies = after.iter().filter(|dependency| failed.contains(*dependency)).cloned().collect();
        let result = match NEVec::try_from_vec(dependencies) {
            Some(dependencies) => Err(NEVec::new(ServiceError::FailedDependencies { service: name.clone(), dependencies })),
            None => self.reconcile(name, changes).await,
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

// --- [CHANGE]

impl ServiceManager {
    pub async fn apply_change(&self, change: &Change) -> Result<(), NEVec<ServiceError>> { self.reconcile(&change.service.name, core::slice::from_ref(change)).await }

    async fn enact(&self, change: &Change) -> Result<(), ServiceError> {
        self.manager.native().apply(self, change).await?;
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
    async fn reconcile(&self, name: &str, changes: &[Change]) -> Result<(), NEVec<ServiceError>> {
        changes.iter().find_map(Change::overridden).map_or(Ok(()), Err)?;
        ServiceId::is_label(name).ok_or_else(|| self.unsupported(name, Field::Text, name.to_owned()))?;
        let affected = changes.iter().filter(|change| !matches!(change.action, Action::Unchanged | Action::Overridden(_))).map(|change| (change.service.scope, change.paths().cloned()));
        let mut units = grouped::<_, _, BTreeSet<_>>(affected)
            .into_iter()
            .map(|(scope, mut stated)| {
                let id = ServiceId::new(name.to_owned(), scope);
                let uploads = self.uploads(&id);
                let outside = changes
                    .iter()
                    .filter(|change| change.service == id)
                    .filter_map(|change| change.upload.as_ref())
                    .map(|(copy, _)| copy)
                    .find(|copy| copy.parent() != Some(uploads.as_path()) || copy.file_name().is_none());
                outside.map_or(Ok(()), |path| Err(self.unsupported(name, Field::Text, path.display().to_string())))?;
                stated.extend(self.associated_paths(&id, has_timer(&stated)));
                stated.insert(uploads);
                let paths = self.service_paths(&id).into_iter().map(|(place, path)| (path, place)).collect::<BTreeMap<_, _>>();
                let paths = stated.into_iter().map(|path| paths.get(&path).copied().ok_or_else(|| self.unsupported(name, Field::Text, path.display().to_string()))).collect::<Result<_, _>>()?;
                Ok::<_, ServiceError>((scope, paths))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let Some((owner, owner_paths)) = units.pop_last() else { return Ok(()) };
        let file = self.journal(&ServiceId::new(name.to_owned(), owner));
        let capture = async |scope, paths: BTreeSet<ServicePath>| -> Result<_, ServiceError> {
            let native = self.manager.native();
            let active = if paths.contains(&ServicePath::Timer) {
                native.schedule_status(self, scope, name).await?.is_some_and(|status| status.active)
            } else {
                let status = OptionFuture::from(native.is_running(self, scope).await?.then(|| self.status(scope, name))).await.transpose()?;
                status.is_some_and(|status| status.active.map_or(status.process != ProcessState::NotLoaded, |_| status.is_active()))
            };
            Ok(Unit { active, paths })
        };
        self.exclusive(name, owner, async {
            let unit = capture(owner, owner_paths).await?;
            let user = OptionFuture::from(units.remove(&Scope::User).map(|paths| capture(Scope::User, paths))).await.transpose()?;
            self.apply_journal(changes, name, file, owner, Journal { stage: Stage::Preparing, unit, user }).await
        })
        .await
    }

    async fn exclusive<T>(&self, name: &str, owner: Scope, work: impl Future<Output = Result<T, NEVec<ServiceError>>>) -> Result<T, NEVec<ServiceError>> {
        let lock = |scope| self.journal(&ServiceId::new(name.to_owned(), scope)).with_extension(format!("{scope}.lock"));
        let failed = |source| NEVec::new(ServiceError::from(source));
        let executing = async {
            match owner {
                Scope::User => work.await,
                Scope::System => self.machine.while_locked(&lock(owner), owner.into(), work, failed).await,
            }
        };
        self.machine.while_locked(&lock(Scope::User), Scope::User.into(), executing, failed).await
    }

    async fn apply_journal(&self, changes: &[Change], name: &str, file: PathBuf, owner: Scope, mut journal: Journal) -> Result<(), NEVec<ServiceError>> {
        let units = journal.units(self, name, owner)?;
        self.record(&journal, &file, owner).await?;
        let outcome = async {
            for (&scope, Unit { paths, .. }) in &units {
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
                    Ok(()) => self.settle(journal, &file, owner, name).await.map(|()| true),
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
                let journal = self.decode(file, &bytes)?;
                let applied = journal.stage == Stage::Applied;
                self.settle(journal, file, owner, self.journal_name(file)?).await?;
                Ok(applied)
            }
            None => Ok(false),
        }
    }

    async fn settle(&self, mut journal: Journal, file: &Path, owner: Scope, name: &str) -> Result<(), NEVec<ServiceError>> {
        let native = self.manager.native();
        let units = journal.units(self, name, owner)?;
        let backups = async |step: Backup| each(&units, async |scope, unit| self.back_up(step, scope, owner, &unit.paths).await).await;
        match journal.stage {
            Stage::Applying | Stage::Restored => {
                if journal.stage == Stage::Applying {
                    each(&units, async |scope, unit| {
                        let id = ServiceId::new(name.to_owned(), scope);
                        native.stop(self, &id, has_timer(&unit.paths)).await
                    })
                    .await?;
                    backups(Backup::Restore).await?;
                    journal.stage = Stage::Restored;
                    self.record(&journal, file, owner).await?;
                }
                each(&units, async |scope, unit| {
                    let id = ServiceId::new(name.to_owned(), scope);
                    native.resume(self, &id, &unit.paths, unit.active).await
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

    fn journal_name<'file>(&self, file: &'file Path) -> Result<&'file str, ServiceError> {
        file.file_stem()
            .and_then(OsStr::to_str)
            .and_then(|stem| stem.strip_prefix('.'))
            .filter(|name| ServiceId::is_label(name))
            .ok_or_else(|| self.unsupported("", Field::Text, file.display().to_string()))
    }

    async fn record(&self, journal: &Journal, file: &Path, owner: Scope) -> Result<(), ServiceError> {
        let bytes = serde_json::to_vec(journal).map_err(|source| ServiceError::Encode { subject: file.display().to_string(), source: Box::new(source) })?;
        let options = WriteOptions { mode: 0o600, privilege: owner.into(), create_new: journal.stage == Stage::Preparing };
        self.machine.write(file, bytes, options).await.map_err(|error| if error.is_existing_file() { ServiceError::Interrupted { journal: file.to_owned() } } else { error.into() })
    }

    fn decode(&self, file: &Path, bytes: &[u8]) -> Result<Journal, ServiceError> { Ok(self.machine.decode(&format!("journal `{}`", file.display()), bytes)?) }
}

async fn each(units: &BTreeMap<Scope, Unit<PathBuf>>, step: impl AsyncFn(Scope, &Unit<PathBuf>) -> Result<(), ServiceError>) -> Result<(), NEVec<ServiceError>> {
    stream::iter(units).then(async |(&scope, unit)| step(scope, unit).await).collect::<Vec<_>>().await.into_iter().collect::<Validated<(), _>>().ok()
}

fn is_connection_lost(errors: &NEVec<ServiceError>) -> bool { errors.iter().any(|error| matches!(error, ServiceError::Machine(source) if source.is_connection_lost())) }

// --- [RECOVERY]

impl ServiceManager {
    pub async fn recover(&self, prefix: &str, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let parallel = if self.manager.native().is_serial() { 1 } else { bound.get() };
        let failed = stream::iter(journals(self, prefix).await?)
            .map(async |(file, owner)| {
                let name = self.journal_name(&file)?;
                self.exclusive(name, owner, async { self.settle_recorded(&file, owner).await.map(drop) }).await
            })
            .buffered(parallel)
            .filter_map(async |result| result.err())
            .flat_map(stream::iter)
            .collect::<Vec<_>>()
            .await;
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)
    }
}

async fn journals(manager: &ServiceManager, prefix: &str) -> Result<impl Iterator<Item = (PathBuf, Scope)>, NEVec<ServiceError>> {
    let prefix = format!(".{prefix}");
    let read = async |scope| manager.read_folder(scope, &manager.folders(scope).state, &prefix).await.map(|files| files.into_keys().map(move |path| (path, scope)));
    let (user, system) = futures::future::join(read(Scope::User), read(Scope::System)).await;
    Ok(Validated::from(user).map2(Validated::from(system), core::iter::chain).ok()?.filter(|(file, ..)| file.extension() == Some(OsStr::new("journal"))))
}

pub(crate) async fn interrupted(manager: &ServiceManager, prefix: &str) -> Result<BTreeSet<PathBuf>, NEVec<ServiceError>> { Ok(journals(manager, prefix).await?.map(|(path, _)| path).collect()) }
