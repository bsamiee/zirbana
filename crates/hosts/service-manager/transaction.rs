use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use futures::future::{LocalBoxFuture, OptionFuture};
use futures::{FutureExt, StreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana_machine::files::Placement;
use zirbana_terminal::process::ExitStatus;

use crate::errors::{Field, ServiceError};
use crate::manager::{ServiceManager, Supervisor};
use crate::plan::{Action, Change, Plan};
use crate::readiness::wait;
use crate::service::{FileKind, ServiceId, has_timer};
use crate::status::ProcessState;
use crate::supervision::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Serialize)]
struct Journal {
    active: bool,
    timer: bool,
    paths: Vec<PathBuf>,
}

struct Unit<'plan> {
    id: ServiceId,
    changes: Vec<&'plan Change>,
    journal: Journal,
}

#[derive(Default)]
struct Progress<'plan> {
    live: Vec<Unit<'plan>>,
    failed: BTreeSet<String>,
    errors: Vec<ServiceError>,
}

impl<'plan> Progress<'plan> {
    fn settled(mut self, outcomes: impl IntoIterator<Item = (Vec<String>, Result<(), ServiceError>)>) -> Self {
        for (names, outcome) in outcomes {
            if let Err(error) = outcome {
                self.failed.extend(names);
                self.errors.push(error);
            }
        }
        self.live.retain(|unit| !self.failed.contains(&unit.id.name));
        self
    }

    async fn each(self, bound: NonZero<usize>, step: impl AsyncFn(&Unit<'plan>) -> Result<(), ServiceError>) -> Self {
        let outcomes = stream::iter(&self.live).map(async |unit| (vec![unit.id.name.clone()], step(unit).await)).buffer_unordered(bound.get()).collect::<Vec<_>>().await;
        self.settled(outcomes)
    }

    async fn scoped(self, step: impl AsyncFn(Scope, Vec<&Unit<'plan>>) -> Result<(), ServiceError>) -> Self {
        let mut outcomes = Vec::new();
        for scope in Scope::ALL {
            let units = self.live.iter().filter(|unit| unit.id.scope == scope).collect::<Vec<_>>();
            if !units.is_empty() {
                outcomes.push((units.iter().map(|unit| unit.id.name.clone()).collect(), step(scope, units).await));
            }
        }
        self.settled(outcomes)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [APPLY]

impl ServiceManager {
    pub async fn apply(&self, plan: &Plan, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        NEVec::try_from_vec(plan.interrupted().map(|journal| ServiceError::Interrupted { journal: journal.to_owned() }).collect()).map_or(Ok(()), Err)?;
        let scopes = plan.stages().flatten().filter(|change| change.is_effective()).map(|change| change.service.scope).collect::<BTreeSet<_>>();
        let work = async {
            let supervisors = self.supervisors(&scopes).await?;
            let (mut failed, mut failures) = (BTreeSet::new(), Vec::new());
            for stage in &plan.stages {
                let mut units = Vec::new();
                for service in stage {
                    let dependencies = service.after.iter().filter(|dependency| failed.contains(*dependency)).cloned().collect();
                    let refused = match NEVec::try_from_vec(dependencies) {
                        Some(dependencies) => Some(ServiceError::FailedDependencies { service: service.name.clone(), dependencies }),
                        None if !ServiceId::is_label(&service.name) => Some(self.unsupported(&service.name, Field::Text, service.name.clone())),
                        None => service.changes.iter().find_map(|change| match &change.action {
                            Action::Overridden(paths) => Some(ServiceError::Overridden { service: change.service.clone(), paths: paths.clone() }),
                            _ => None,
                        }),
                    };
                    match refused {
                        Some(error) => {
                            failed.insert(service.name.clone());
                            failures.push(error);
                        }
                        None => units.extend(self.affected(&service.changes)),
                    }
                }
                let (names, errors) = self.apply_stage(&supervisors, units, bound).await;
                failed.extend(names);
                failures.extend(errors);
            }
            NEVec::try_from_vec(failures).map_or(Ok(()), Err)
        };
        let owners = plan.owners.iter().map(String::as_str).collect::<Vec<_>>();
        self.exclusive(&owners, &scopes, work.boxed_local()).await
    }

    pub async fn apply_change(&self, change: &Change) -> Result<(), NEVec<ServiceError>> { self.apply(&Plan::from(change), NonZero::<usize>::MIN).await }

    fn affected<'plan>(&self, changes: &'plan [Change]) -> Vec<Unit<'plan>> {
        let effective = |scope| changes.iter().filter(move |change| change.is_effective() && change.service.scope == scope).collect::<Vec<_>>();
        let units = Scope::ALL.into_iter().map(effective).filter_map(|scoped| {
            let id = scoped.first()?.service.clone();
            let timer = scoped.iter().any(|change| match &change.action {
                Action::Start(files) | Action::Restart(files) | Action::Install(files) => has_timer(files.keys()),
                Action::Remove(paths) => has_timer(paths),
                Action::Unchanged | Action::Overridden(_) => false,
            });
            let paths = self.owned_paths(&id, timer).into_iter().chain([self.uploads(&id)]).collect();
            Some(Unit { id, changes: scoped, journal: Journal { active: false, timer, paths } })
        });
        units.collect()
    }

    async fn supervisors(&self, scopes: &BTreeSet<Scope>) -> Result<BTreeMap<Scope, Option<Box<dyn Supervisor + '_>>>, ServiceError> {
        let mut reached = BTreeMap::new();
        for &scope in scopes {
            reached.insert(scope, self.connect(scope, scope.into()).await?);
        }
        Ok(reached)
    }

    async fn apply_stage(&self, supervisors: &BTreeMap<Scope, Option<Box<dyn Supervisor + '_>>>, units: Vec<Unit<'_>>, bound: NonZero<usize>) -> (BTreeSet<String>, Vec<ServiceError>) {
        let supervisor = |scope: Scope| supervisors.get(&scope).and_then(Option::as_deref);
        let observed = stream::iter(units).map(async |mut unit| {
            let active = OptionFuture::from(supervisor(unit.id.scope).map(|supervisor| is_active(supervisor, &unit))).await.transpose();
            (unit.id.name.clone(), active.map(|active| unit.journal.active = active == Some(true)).map(|()| unit))
        });
        let (captured, outcomes): (Vec<_>, Vec<_>) = observed.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_map(|(name, outcome)| match outcome {
            Ok(unit) => Either::Left(unit),
            Err(error) => Either::Right((vec![name], Err(error))),
        });
        let progress = Progress { live: captured, ..Progress::default() }
            .settled(outcomes)
            .scoped(async |scope, held| self.record(scope, &held).await)
            .await
            .each(bound, async |unit| match supervisor(unit.id.scope) {
                Some(supervisor) if unit.changes.iter().any(|change| matches!(change.action, Action::Remove(_))) => supervisor.stop(&unit.id.name, unit.journal.timer, true).await,
                _ => Ok(()),
            })
            .await
            .scoped(async |scope, held| Ok(self.machine.place(held.into_iter().flat_map(placements).collect::<Vec<_>>().iter(), scope.into()).await?))
            .await
            .each(bound, async |unit| {
                for (copy, source) in unit.changes.iter().filter_map(|change| change.upload.as_ref()) {
                    self.machine.upload(source, copy, 0o755, unit.id.scope.into()).await?;
                }
                Ok(())
            })
            .await
            .scoped(async |scope, _| OptionFuture::from(supervisor(scope).map(Supervisor::reload)).await.transpose().map(drop))
            .await
            .each(bound, async |unit| {
                for change in &unit.changes {
                    let restart = matches!(change.action, Action::Restart(_));
                    let starts = restart || matches!(change.action, Action::Start(_)) || (unit.journal.timer && matches!(change.action, Action::Install(_)));
                    if let Some(supervisor) = supervisor(unit.id.scope).filter(|_| starts) {
                        supervisor.start(&unit.id.name, unit.journal.timer, restart).await?;
                    }
                    OptionFuture::from(change.readiness.as_ref().map(|readiness| wait(&self.machine, unit.id.scope, &unit.id.name, readiness))).await.transpose()?;
                }
                Ok(())
            })
            .await;
        let Progress { live, failed, mut errors } = progress;
        let kept = live.iter().map(|unit| unit.id.clone()).collect::<BTreeSet<_>>();
        let settle = async |manager: &Self| {
            let forgotten = manager.forget(&kept).await;
            iter::chain(forgotten.err(), manager.revert(&failed, bound).await.err().into_iter().flatten()).collect::<Vec<_>>()
        };
        let settled = if errors.iter().any(ServiceError::is_connection_lost) { None } else { Some(settle(self).await).filter(|left| !left.iter().any(ServiceError::is_connection_lost)) };
        errors.extend(match settled {
            Some(settled) => settled,
            None => match self.machine.reconnect().await {
                Ok(machine) => settle(&Self { machine, ..self.clone() }).await,
                Err(source) => vec![source.into()],
            },
        });
        (failed, errors)
    }
}

fn placements(unit: &Unit<'_>) -> Vec<Placement> {
    let absent = unit.journal.paths.iter().map(|path| (path.clone(), None));
    let kept = |path: &PathBuf| unit.changes.iter().any(|change| change.upload.as_ref().is_some_and(|(copy, _)| copy.starts_with(path)));
    let files = unit.changes.iter().flat_map(|change| match &change.action {
        Action::Start(files) | Action::Restart(files) | Action::Install(files) => files.iter().map(|(path, entry)| (path.clone(), Some(entry.clone()))).collect(),
        Action::Remove(paths) => paths.iter().map(|path| (path.clone(), None)).collect(),
        Action::Unchanged | Action::Overridden(_) => Vec::new(),
    });
    let placed = absent.chain(files).filter(|(path, _)| !kept(path)).collect::<BTreeMap<_, _>>();
    placed.into_iter().map(|(path, entry)| Placement { mode: FileKind::of(&path).map_or(0o644, FileKind::mode), path, entry }).collect()
}

async fn is_active(supervisor: &dyn Supervisor, Unit { id, journal, .. }: &Unit<'_>) -> Result<bool, ServiceError> {
    if journal.timer {
        return supervisor.schedule(&id.name).await.map(|status| status.active);
    }
    supervisor.status(&id.name).await.map(|status| status.active.map_or(status.process != ProcessState::NotLoaded, |_| status.is_active()))
}

// --- [EXCLUSION]

impl ServiceManager {
    fn exclusive<'held, T: 'held>(
        &'held self,
        owners: &'held [&'held str],
        scopes: &BTreeSet<Scope>,
        work: LocalBoxFuture<'held, Result<T, NEVec<ServiceError>>>,
    ) -> LocalBoxFuture<'held, Result<T, NEVec<ServiceError>>> {
        scopes.iter().rev().flat_map(|&scope| owners.iter().rev().map(move |owner| (scope, owner))).fold(work, |held, (scope, owner)| {
            async move {
                let path = self.state_path(&ServiceId::new((*owner).to_owned(), scope), "lock");
                self.machine.while_locked(&path, scope.into(), held, |source| NEVec::new(ServiceError::from(source))).await
            }
            .boxed_local()
        })
    }

    pub async fn recover(&self, prefix: &str, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let mut interrupted = BTreeMap::<Scope, BTreeSet<String>>::new();
        for scope in Scope::ALL {
            let held = self.machine.read_folders([self.folders(scope).state.as_path()], prefix, scope.into()).await.map_err(ServiceError::from)?;
            let journals = held.keys().filter(|path| FileKind::of(path) == Some(FileKind::Journal)).filter_map(|path| path.file_stem()?.to_str().map(str::to_owned)).collect::<BTreeSet<_>>();
            if !journals.is_empty() {
                interrupted.insert(scope, journals);
            }
        }
        if interrupted.is_empty() {
            return Ok(());
        }
        let (scopes, names) = (interrupted.keys().copied().collect(), interrupted.into_values().flatten().collect());
        self.exclusive(&[prefix], &scopes, async { self.revert(&names, bound).await }.boxed_local()).await
    }
}

// --- [JOURNAL]

const KEEP: &str = r#"
    set -e
    system=$(uname -s)
    keep() {
        test -e "$1" || test -L "$1" || return 0
        case $system in Linux) cp -al -- "$1" "$2" 2>/dev/null && return; rm -rf -- "$2";; esac
        cp -a -- "$1" "$2"
    }
    persist() { case $system in Linux) sync "$1";; *) sync;; esac; }
    state=$1
    shift"#;

impl ServiceManager {
    async fn record(&self, scope: Scope, units: &[&Unit<'_>]) -> Result<(), ServiceError> {
        const RECORD: &str = r#"
            mkdir -p -- "$state"
            while test $# -gt 0; do
                record=$state/$1.journal backup=$state/$1.backup written=$state/.$1.journal
                test ! -e "$record" || { printf '%s' "$record"; exit 3; }
                rm -rf -- "$backup"
                mkdir -m 700 -- "$backup"
                (umask 077; printf '%s' "$2" > "$written")
                count=$3
                shift 3
                while test "$count" -gt 0; do keep "$1" "$backup/$count"; count=$((count - 1)); shift; done
                persist "$written"
                mv -f -- "$written" "$record"
            done
            persist "$state""#;
        const INTERRUPTED: ExitStatus = ExitStatus::Exited(3);
        let mut arguments = Vec::new();
        for Unit { id, journal, .. } in units {
            let encoded = serde_json::to_string(journal).map_err(|source| ServiceError::Encode { subject: id.name.clone(), source: Box::new(source) })?;
            arguments.extend([OsString::from(&id.name), encoded.into(), journal.paths.len().to_string().into()]);
            arguments.extend(journal.paths.iter().map(OsString::from));
        }
        let command = self.keeping(scope, RECORD, arguments);
        let output = self.machine.run(command, &[], scope.into()).await?;
        match output.status {
            INTERRUPTED => Err(ServiceError::Interrupted { journal: PathBuf::from(String::from_utf8_lossy_owned(output.stdout)) }),
            _ => Ok(self.machine.require_success(output, || "record service files".to_owned()).map(drop)?),
        }
    }

    async fn forget(&self, units: &BTreeSet<ServiceId>) -> Result<(), ServiceError> {
        const FORGET: &str = r#"
            for name do rm -f -- "$state/$name.journal"; done
            persist "$state"
            for name do rm -rf -- "$state/$name.backup"; done"#;
        for scope in Scope::ALL {
            let names = units.iter().filter(|id| id.scope == scope).map(|id| OsString::from(&id.name)).collect::<Vec<_>>();
            if !names.is_empty() {
                self.machine.exec(self.keeping(scope, FORGET, names), &[], scope.into()).await?;
            }
        }
        Ok(())
    }

    async fn revert(&self, names: &BTreeSet<String>, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        const RESTORE: &str = r#"
            while test $# -gt 0; do
                backup=$state/$1.backup
                count=$2
                shift 2
                while test "$count" -gt 0; do rm -rf -- "$1"; keep "$backup/$count" "$1"; count=$((count - 1)); shift; done
            done"#;
        let mut units = Vec::new();
        for scope in Scope::ALL {
            let ids = names.iter().map(|name| ServiceId::new(name.clone(), scope));
            let paths = ids.map(|id| (self.state_path(&id, "journal"), id)).collect::<BTreeMap<_, _>>();
            let held = self.machine.read_all(paths.keys().map(PathBuf::as_path), scope.into()).await.map_err(ServiceError::from)?;
            for (path, bytes) in held {
                let journal = self.machine.decode::<Journal>(&format!("journal `{}`", path.display()), &bytes).map_err(ServiceError::from)?;
                units.extend(paths.get(&path).cloned().map(|id| Unit { id, changes: Vec::new(), journal }));
            }
        }
        if units.is_empty() {
            return Ok(());
        }
        let supervisors = self.supervisors(&units.iter().map(|unit| unit.id.scope).collect()).await?;
        let supervisor = |scope: Scope| supervisors.get(&scope).and_then(Option::as_deref);
        let progress = Progress { live: units, ..Progress::default() }
            .each(bound, async |Unit { id, journal, .. }| OptionFuture::from(supervisor(id.scope).map(|supervisor| supervisor.stop(&id.name, journal.timer, false))).await.transpose().map(drop))
            .await
            .scoped(async |scope, scoped| {
                let arguments =
                    scoped.into_iter().flat_map(|Unit { id, journal, .. }| iter::chain([OsString::from(&id.name), journal.paths.len().to_string().into()], journal.paths.iter().map(OsString::from)));
                Ok(self.machine.exec(self.keeping(scope, RESTORE, arguments), &[], scope.into()).await.map(drop)?)
            })
            .await
            .scoped(async |scope, _| OptionFuture::from(supervisor(scope).map(Supervisor::reload)).await.transpose().map(drop))
            .await
            .each(bound, async |Unit { id, journal, .. }| match supervisor(id.scope).filter(|_| journal.active) {
                Some(supervisor) => supervisor.start(&id.name, journal.timer, false).await,
                None => Ok(()),
            })
            .await;
        let Progress { live, mut errors, .. } = progress;
        errors.extend(self.forget(&live.into_iter().map(|unit| unit.id).collect()).await.err());
        NEVec::try_from_vec(errors).map_or(Ok(()), Err)
    }

    fn keeping(&self, scope: Scope, operation: &str, arguments: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
        let script = format!("{KEEP}\n{operation}");
        ["sh", "-c", &script, "sh"].map(OsStr::new).into_iter().chain([self.folders(scope).state.as_os_str()]).map(OsStr::to_owned).chain(arguments).collect()
    }
}
