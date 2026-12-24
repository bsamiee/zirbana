use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;

use futures::future::{LocalBoxFuture, OptionFuture, join_all};
use futures::{FutureExt, StreamExt, stream};
use itertools::{Itertools, iproduct};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana_machine::commands::shell;
use zirbana_machine::files::Placement;
use zirbana_terminal::process::ExitStatus;

use crate::errors::{Field, ServiceError};
use crate::manager::{ServiceManager, Supervisor};
use crate::plan::{Action, Change, Plan, interruption};
use crate::readiness::wait;
use crate::service::{FileKind, Service, ServiceId, grouped};
use crate::supervision::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Unit<'plan> {
    id: ServiceId,
    active: bool,
    paths: Vec<PathBuf>,
    #[serde(skip)]
    changes: Vec<&'plan Change>,
}

struct Transaction<'manager, 'plan> {
    manager: &'manager ServiceManager,
    supervisors: BTreeMap<Scope, Option<Box<dyn Supervisor + 'manager>>>,
    bound: NonZero<usize>,
    live: Vec<Unit<'plan>>,
    failed: BTreeSet<String>,
    errors: Vec<ServiceError>,
}

impl<'manager, 'plan> Transaction<'manager, 'plan> {
    async fn open(manager: &'manager ServiceManager, scopes: &BTreeSet<Scope>, bound: NonZero<usize>) -> Result<Self, ServiceError> {
        let mut supervisors = BTreeMap::new();
        for &scope in scopes {
            supervisors.insert(scope, manager.connect(scope, scope.into()).await?);
        }
        Ok(Self { manager, supervisors, bound, live: Vec::new(), failed: BTreeSet::new(), errors: Vec::new() })
    }

    async fn step<Group: Ord>(&mut self, group: impl Fn(&Unit<'plan>) -> Group, work: impl AsyncFn(Scope, Option<&dyn Supervisor>, &[&Unit<'plan>]) -> Result<(), ServiceError>) {
        let groups = grouped::<_, _, Vec<_>>(self.live.iter().map(|unit| ((unit.id.scope, group(unit)), [unit])));
        let outcomes = stream::iter(groups).map(async |((scope, _), units)| {
            let supervisor = self.supervisors.get(&scope).and_then(Option::as_deref);
            work(scope, supervisor, &units).await.map_err(|error| (units.iter().map(|unit| unit.id.name.clone()).collect::<Vec<_>>(), error))
        });
        let failures = outcomes.buffer_unordered(self.bound.get()).filter_map(async |outcome| outcome.err()).collect::<Vec<_>>().await;
        self.fail(failures);
    }

    fn fail(&mut self, failures: impl IntoIterator<Item = (Vec<String>, ServiceError)>) {
        for (names, error) in failures {
            self.failed.extend(names);
            self.errors.push(error);
        }
        self.live.retain(|unit| !self.failed.contains(&unit.id.name));
    }

    async fn change(&mut self) {
        let Self { manager, .. } = *self;
        self.step(whole, async |scope, supervisor, units| {
            let observed = units.iter().map(async |&unit| {
                let status = OptionFuture::from(supervisor.map(|supervisor| supervisor.status(&unit.id.name))).await.transpose()?;
                Ok::<_, ServiceError>(Unit { active: status.is_some_and(|status| status.is_active()), ..unit.clone() })
            });
            manager.journal(scope, "record", &join_all(observed).await.into_iter().collect::<Result<Vec<_>, _>>()?).await
        })
        .await;
        self.step(name, async |_, supervisor, units| {
            let retired = units.iter().flat_map(|unit| &unit.changes).find(|change| matches!(change.action, Action::Remove(_)));
            OptionFuture::from(supervisor.zip(retired).map(|(supervisor, change)| supervisor.stop(&change.service.name, true))).await.transpose().map(drop)
        })
        .await;
        self.step(whole, async |scope, supervisor, units| {
            manager.machine.place(&units.iter().copied().flat_map(placements).collect::<Vec<_>>(), scope.into()).await?;
            OptionFuture::from(supervisor.map(Supervisor::reload)).await.transpose().map(drop)
        })
        .await;
        self.step(name, async |scope, supervisor, units| {
            for Change { service, action, upload, readiness } in units.iter().flat_map(|unit| &unit.changes) {
                if let Some((copy, source)) = upload {
                    manager.machine.upload(source, copy, 0o755, scope.into()).await?;
                }
                match (supervisor, action) {
                    (Some(supervisor), Action::Start(_)) => supervisor.start(&service.name, false).await?,
                    (Some(supervisor), Action::Restart(_)) => supervisor.start(&service.name, true).await?,
                    (None, _) | (_, Action::Install(_) | Action::Unchanged | Action::Remove(_) | Action::Overridden(_)) => (),
                }
                OptionFuture::from(readiness.as_ref().map(|readiness| wait(&manager.machine, scope, &service.name, readiness))).await.transpose()?;
            }
            Ok(())
        })
        .await;
    }

    async fn revert(&mut self) {
        let Self { manager, .. } = *self;
        self.step(name, async |_, supervisor, units| {
            let stopping = supervisor.into_iter().flat_map(|supervisor| units.iter().map(|unit| supervisor.stop(&unit.id.name, false)));
            join_all(stopping).await.into_iter().collect()
        })
        .await;
        self.step(whole, async |scope, supervisor, units| {
            manager.journal(scope, "restore", units.iter().copied()).await?;
            OptionFuture::from(supervisor.map(Supervisor::reload)).await.transpose().map(drop)
        })
        .await;
        self.step(name, async |_, supervisor, units| {
            let starting = supervisor.into_iter().flat_map(|supervisor| units.iter().filter(|unit| unit.active).map(|unit| supervisor.start(&unit.id.name, false)));
            join_all(starting).await.into_iter().collect()
        })
        .await;
    }
}

const fn whole(_: &Unit<'_>) {}

fn name(unit: &Unit<'_>) -> String { unit.id.name.clone() }

fn placements(Unit { paths, changes, .. }: &Unit<'_>) -> Vec<Placement> {
    let kept = changes.iter().filter_map(|change| change.upload.as_ref()).map(|(copy, _)| copy).collect::<Vec<_>>();
    let removed = paths.iter().chain(changes.iter().flat_map(|change| change.action.removed())).map(|path| (path, None));
    let written = changes.iter().filter_map(|change| change.action.files()).flatten().map(|(path, entry)| (path, Some(entry.clone())));
    let placed = removed.chain(written).filter(|(path, _)| !kept.iter().any(|copy| copy.starts_with(path))).collect::<BTreeMap<_, _>>();
    placed.into_iter().map(|(path, entry)| Placement { path: path.clone(), entry, mode: if matches!(FileKind::of(path), Some(FileKind::Plist | FileKind::Env)) { 0o600 } else { 0o644 } }).collect()
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHANGES]

impl ServiceManager {
    pub async fn apply(&self, plan: &Plan, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        NEVec::try_from_vec(plan.interrupted().map(|journal| ServiceError::Interrupted { journal: journal.to_owned() }).collect()).map_or(Ok(()), Err)?;
        let scopes = plan.stages().flatten().filter(|change| change.is_effective()).map(|change| change.service.scope).collect();
        let work = async {
            let mut transaction = Transaction::open(self, &scopes, bound).await?;
            for stage in &plan.stages {
                let units = grouped::<_, _, Vec<_>>(stage.iter().filter(|change| change.is_effective()).map(|change| (&change.service, [change]))).into_iter().map(|(id, changes)| Unit {
                    id: id.clone(),
                    active: false,
                    paths: self.owned_paths(id).into_iter().chain([self.uploads(id)]).collect(),
                    changes,
                });
                transaction.live = units.collect();
                let refused = stage.iter().filter_map(|change| Some((vec![change.service.name.clone()], self.refusal(plan, change, &transaction.failed)?))).unique_by(|(name, _)| name.clone());
                let refused = refused.collect::<Vec<_>>();
                transaction.fail(refused);
                transaction.change().await;
                let left = self.settle(&transaction).await;
                transaction.errors.extend(left);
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

    async fn settle(&self, Transaction { live, failed, errors, bound, .. }: &Transaction<'_, '_>) -> Vec<ServiceError> {
        let lost = |failures: &[ServiceError]| failures.iter().any(ServiceError::is_connection_lost);
        let settling = async |manager: &Self| {
            let forgotten = manager.forget(live).await;
            iter::chain(forgotten, manager.revert(failed, *bound).await.err().into_iter().flatten()).collect::<Vec<_>>()
        };
        let settled = OptionFuture::from((!lost(errors)).then(|| settling(self))).await.filter(|left| !lost(left));
        match settled {
            Some(left) => left,
            None => match self.machine.reconnect().await {
                Ok(machine) => settling(&Self { machine, ..self.clone() }).await,
                Err(source) => vec![source.into()],
            },
        }
    }

    pub async fn recover(&self, prefix: &str, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let mut interrupted = BTreeSet::new();
        for scope in Scope::ALL {
            let held = self.read_units(scope, prefix).await?;
            interrupted.extend(held.keys().filter_map(|path| interruption(prefix, path)).map(|name| (scope, name.to_owned())));
        }
        let (scopes, names): (BTreeSet<_>, BTreeSet<_>) = interrupted.into_iter().unzip();
        if scopes.is_empty() {
            return Ok(());
        }
        self.exclusive(&BTreeSet::from([prefix.to_owned()]), &scopes, self.revert(&names, bound).boxed_local()).await
    }

    async fn revert(&self, names: &BTreeSet<String>, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
        let mut units = Vec::new();
        for scope in Scope::ALL {
            let paths = names.iter().map(|name| self.state_path(&ServiceId::new(name.clone(), scope), "journal")).collect::<Vec<_>>();
            let held = self.machine.read_all(paths.iter().map(PathBuf::as_path), scope.into()).await.map_err(ServiceError::from)?;
            let journals = held.iter().map(|(path, bytes)| self.machine.decode::<Unit<'_>>(&format!("journal `{}`", path.display()), bytes));
            units.extend(journals.collect::<Result<Vec<_>, _>>().map_err(ServiceError::from)?);
        }
        let mut transaction = Transaction::open(self, &units.iter().map(|unit| unit.id.scope).collect(), bound).await?;
        transaction.live = units;
        transaction.revert().await;
        transaction.errors.extend(self.forget(&transaction.live).await);
        NEVec::try_from_vec(transaction.errors).map_or(Ok(()), Err)
    }

    async fn exclusive(&self, owners: &BTreeSet<String>, scopes: &BTreeSet<Scope>, work: LocalBoxFuture<'_, Result<(), NEVec<ServiceError>>>) -> Result<(), NEVec<ServiceError>> {
        let locks = iproduct!(scopes, owners).map(|(&scope, owner)| (scope, self.state_path(&ServiceId::new(owner.clone(), scope), "lock"))).collect::<Vec<_>>();
        let locked = locks.iter().rev().fold(work, |held, (scope, path)| self.machine.while_locked(path, (*scope).into(), held, |source| NEVec::new(ServiceError::from(source))).boxed_local());
        locked.await
    }
}

// --- [JOURNAL]

impl ServiceManager {
    async fn forget(&self, units: &[Unit<'_>]) -> Vec<ServiceError> {
        let forgetting = Scope::ALL.map(async |scope| {
            let owned = units.iter().filter(|unit| unit.id.scope == scope);
            let left = owned.flat_map(|unit| ["journal", "backup"].map(|extension| Placement { path: self.state_path(&unit.id, extension), entry: None, mode: 0 }));
            self.machine.place(&left.collect::<Vec<_>>(), scope.into()).await
        });
        join_all(forgetting).await.into_iter().filter_map(Result::err).map(ServiceError::from).collect()
    }

    async fn journal<'unit>(&self, scope: Scope, operation: &str, units: impl IntoIterator<Item = &'unit Unit<'unit>>) -> Result<(), ServiceError> {
        const INTERRUPTED: ExitStatus = ExitStatus::Exited(3);
        const JOURNAL: &str = r#"
            set -e
            system=$(uname -s)
            keep() {
                test -e "$1" || test -L "$1" || return 0
                case $system in Linux) cp -al -- "$1" "$2" 2>/dev/null && return; rm -rf -- "$2";; esac
                cp -a -- "$1" "$2"
            }
            persist() { case $system in Linux) sync "$1";; *) sync;; esac; }
            operation=$1 state=$2
            shift 2
            while test $# -gt 0; do
                record=$state/$1.journal backup=$state/$1.backup written=$state/.$1.journal encoded=$2 count=$3
                shift 3
                case $operation in
                    record)
                        test ! -e "$record" || { printf '%s' "$record"; exit 3; }
                        mkdir -p -- "$state"
                        rm -rf -- "$backup"
                        mkdir -m 700 -- "$backup"
                        (umask 077; printf '%s' "$encoded" > "$written");;
                esac
                while test "$count" -gt 0; do
                    case $operation in
                        record) keep "$1" "$backup/$count";;
                        restore) rm -rf -- "$1"; keep "$backup/$count" "$1";;
                    esac
                    count=$((count - 1))
                    shift
                done
                case $operation in record) persist "$written"; mv -f -- "$written" "$record"; persist "$state";; esac
            done"#;
        let mut arguments = vec![OsString::from(operation), self.folders(scope).state.clone().into()];
        for unit in units {
            let encoded = serde_json::to_string(unit).map_err(std::io::Error::from)?;
            arguments.extend([OsString::from(&unit.id.name), encoded.into(), unit.paths.len().to_string().into()]);
            arguments.extend(unit.paths.iter().map(OsString::from));
        }
        if arguments.len() == 2 {
            return Ok(());
        }
        match self.machine.run(shell(JOURNAL, arguments), &[], scope.into()).await? {
            interrupted if interrupted.status == INTERRUPTED => Err(ServiceError::Interrupted { journal: PathBuf::from(String::from_utf8_lossy_owned(interrupted.stdout)) }),
            output => Ok(self.machine.require_success(output, || format!("{operation} service files")).map(drop)?),
        }
    }
}
