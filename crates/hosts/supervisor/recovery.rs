use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use futures::{StreamExt, stream};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use validated::Validated;
use zirbana_document::host::paths::{Directory, EngineHome, Location};
use zirbana_document::host::{Os, Scope};
use zirbana_document::process::Start;
use zirbana_ssh::SshError;
use zirbana_ssh::file::WriteOptions;

use crate::endpoint::{Endpoint, command, contents, failed, named, os, privilege, ran, removed, succeeded, write};
use crate::error::{Call, SupervisorError};
use crate::jobs::{Act, Change, JobKey, Kind, Shown, Status, folder, job_path};
use crate::launchd;
use crate::systemd::{drop_ins, link, managed, reset, systemctl, timer_paths};

// --- [JOURNAL] -------------------------------------------------------------------------

#[derive(Clone, Copy, Deserialize, Serialize)]
enum Phase {
    Staging,
    Preparing,
    Applying,
    Applied,
}

#[derive(Deserialize, Serialize)]
struct Unit {
    active: bool,
    #[serde(default)]
    timer: bool,
    paths: BTreeSet<PathBuf>,
}

#[derive(Deserialize, Serialize)]
struct Intent {
    name: String,
    phase: Phase,
    #[serde(default)]
    scoped_staging: bool,
    scopes: BTreeMap<Scope, Unit>,
}

impl Intent {
    fn restrict(&self, on: Endpoint<'_>, home: &Path, file: &Path, owner: Scope) -> Result<(), SupervisorError> {
        (receipt(EngineHome::new(owner, home), &self.name)?.as_path() == file).ok_or_else(|| SupervisorError::ForeignReceipt { path: file.to_owned() })?;
        (!self.scoped_staging || self.scopes.last_key_value().is_some_and(|(&scope, _)| scope == owner)).then_some(()).ok_or_else(|| SupervisorError::ForeignReceipt { path: file.to_owned() })?;
        self.scopes.iter().try_for_each(|(&scope, unit)| {
            let scoped = EngineHome::new(scope, home);
            let name = &self.name;
            let uploaded = scoped.path(Location::Uploads { name });
            let paths = match os(on) {
                Os::Linux => [uploaded, scoped.path(Location::Environment { name }), drop_ins(scoped, name)]
                    .into_iter()
                    .chain(timer_paths(&folder(Os::Linux, scoped), name))
                    .chain(link(Os::Linux, scoped, name))
                    .collect::<BTreeSet<_>>(),
                Os::Macos => [uploaded, job_path(Os::Macos, scoped, name, Start::Manual), job_path(Os::Macos, scoped, name, Start::Login)].into(),
            };
            let foreign = unit.paths.iter().find(|path| !paths.contains(*path));
            foreign.map_or(Ok(()), |path| Err(SupervisorError::ForeignReceipt { path: path.clone() }))
        })
    }

    async fn write(&self, on: Endpoint<'_>, file: &Path, owner: Scope) -> Result<(), SupervisorError> {
        let bytes = serde_json::to_vec(self).map_err(|source| SupervisorError::Journal { path: file.to_owned(), source })?;
        let create_new = matches!(self.phase, Phase::Staging | Phase::Preparing);
        let options = WriteOptions { mode: 0o600, privilege: privilege(owner), create_new };
        match write(on, file, options, bytes).await {
            Err(SupervisorError::Ssh(SshError::FileExists { .. })) => Err(SupervisorError::Pending { path: file.to_owned() }),
            Err(SupervisorError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => Err(SupervisorError::Pending { path: file.to_owned() }),
            result => result,
        }
    }

    async fn settle(&self, on: Endpoint<'_>, file: PathBuf, owner: Scope) -> Result<(), NEVec<SupervisorError>> {
        let operation = match self.phase {
            Phase::Applied | Phase::Preparing => Native::Discard,
            Phase::Staging | Phase::Applying => Native::Restore,
        };
        let invocation = async |scope, arguments: &[&str], accepted: &[u32]| {
            let answer = ran(on, systemctl(on, scope, scope).args(arguments), &[]).await?;
            accepted.contains(&answer.1.status).ok_or_else(|| failed(on, answer))
        };
        let running = stream::iter(&self.scopes)
            .then(async |(&scope, unit): (&Scope, &Unit)| {
                let active = match (self.phase, os(on)) {
                    (Phase::Applying, Os::Linux) => managed(on, scope).await?,
                    (Phase::Applying, Os::Macos) => true,
                    _ => false,
                };
                Ok::<_, SupervisorError>((scope, unit, active))
            })
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Validated<Vec<_>, _>>()
            .ok()?;
        let target = |unit: &Unit| format!("{}.{}", self.name, if unit.timer { "timer" } else { "service" });
        let apply = async |step: Native| {
            stream::iter(&running)
                .then(async |(scope, unit, _): &(Scope, &Unit, bool)| step.apply(on, *scope, self.scoped_staging.then_some(owner), &unit.paths).await)
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .collect::<Validated<(), _>>()
                .ok()
        };
        match self.phase {
            Phase::Applying => {
                stream::iter(&running)
                    .then(async |(scope, unit, active): &(Scope, &Unit, bool)| match (*active, os(on)) {
                        (true, Os::Linux) => {
                            let service = format!("{}.service", self.name);
                            let timer = unit.timer.then(|| format!("{}.timer", self.name));
                            let mut arguments = vec!["stop", "--"];
                            arguments.extend(timer.as_deref());
                            arguments.push(&service);
                            invocation(*scope, &arguments, &[0, 5]).await
                        }
                        (true, Os::Macos) => launchd::stop(*scope, &self.name).await,
                        (false, _) => Ok(()),
                    })
                    .collect::<Vec<_>>()
                    .await
                    .into_iter()
                    .collect::<Validated<(), _>>()
                    .ok()?;
                apply(operation).await?;
                stream::iter(&running)
                    .then(async |(scope, unit, active): &(Scope, &Unit, bool)| match (*active, os(on)) {
                        (true, Os::Linux) => {
                            invocation(*scope, &["daemon-reload"], &[0]).await?;
                            if unit.active {
                                let unit = target(unit);
                                reset(on, *scope, &unit, true).await?;
                                invocation(*scope, &["start", "--", &unit], &[0, 5]).await
                            } else {
                                Ok(())
                            }
                        }
                        (true, Os::Macos) if unit.active => {
                            let files = unit.paths.iter().filter(|path| Kind::of(path) == Some(Kind::List)).map(PathBuf::as_path);
                            let held = contents(on, *scope, files).await?;
                            match held.first_key_value() {
                                Some((path, _)) => launchd::resume(*scope, path).await,
                                None => Ok(()),
                            }
                        }
                        _ => Ok(()),
                    })
                    .collect::<Vec<_>>()
                    .await
                    .into_iter()
                    .collect::<Validated<(), _>>()
                    .ok()?;
            }
            Phase::Preparing | Phase::Staging | Phase::Applied => apply(operation).await?,
        }
        removed(on, owner, [file]).await.map_err(NEVec::new)
    }
}

#[derive(Clone, Copy)]
enum Native {
    Stage,
    Restore,
    Discard,
}

impl Native {
    async fn apply(self, target: Endpoint<'_>, scope: Scope, owner: Option<Scope>, files: &BTreeSet<PathBuf>) -> Result<(), SupervisorError> {
        let operation = match self {
            Self::Stage =>
                r#"
                mkdir -p -- "${path%/*}"
                mkdir -- "$staged"
                if test -e "$path" || test -L "$path"; then
                    case $(uname -s) in
                        Linux) cp -al -- "$path" "$staged/previous";;
                        *) cp -a -- "$path" "$staged/previous";;
                    esac
                else
                    touch -- "$staged/absent"
                fi"#,
            Self::Restore =>
                r#"
                if test -e "$staged/previous" || test -L "$staged/previous"; then
                    rm -rf -- "$path"
                    mv -- "$staged/previous" "$path"
                    rmdir -- "$staged"
                elif test -e "$staged/absent"; then
                    rm -rf -- "$path" "$staged"
                elif test -d "$staged"; then
                    rmdir -- "$staged"
                fi"#,
            Self::Discard => r#"rm -rf -- "$staged""#,
        };
        let script = format!(
            r#"set -e
            owner=$1
            shift
            for path do
                staged="${{path%/*}}/.${{path##*/}}.pending${{owner:+.$owner}}"
                {operation}
            done"#
        );
        let owner = owner.map_or_else(String::new, |job_scope| job_scope.to_string());
        let arguments = [OsStr::new("-c"), OsStr::new(&script), OsStr::new("sh"), OsStr::new(&owner)];
        succeeded(target, ran(target, command(target, scope, "sh").args(arguments).args(files), &[]).await?).map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn published(on: Endpoint<'_>, home: &Path, prefix: &str) -> Result<impl Iterator<Item = (PathBuf, Vec<u8>, Scope)>, NEVec<SupervisorError>> {
    let prefix = format!(".{prefix}");
    let receipts = async |scope| {
        let folder = EngineHome::new(scope, home).path(Location::Directory(Directory::Daemons));
        named(on, scope, &folder, &prefix).await.map(|files| files.into_iter().map(move |(path, bytes)| (path, bytes, scope)))
    };
    let (user, system) = futures::join!(receipts(Scope::User), receipts(Scope::System));
    Ok(Validated::from(user).map2(Validated::from(system), core::iter::chain).ok()?.filter(|(file, _, _)| file.extension() == Some(OsStr::new("receipt"))))
}

pub(crate) async fn pending(on: Endpoint<'_>, home: &Path, prefix: &str) -> Result<BTreeSet<PathBuf>, NEVec<SupervisorError>> {
    Ok(published(on, home, prefix).await?.map(|(path, _, _)| path).collect())
}

pub(crate) async fn recover(on: Endpoint<'_>, home: &Path, prefix: &str, bound: NonZero<usize>) -> Result<(), NEVec<SupervisorError>> {
    let published = published(on, home, prefix).await?;
    let parallel = match os(on) { Os::Linux => 1, Os::Macos => bound.get() };
    let failed = stream::iter(published)
        .map(async |(file, bytes, owner)| intent(on, home, &file, &bytes, owner)?.settle(on, file, owner).await)
        .buffered(parallel)
        .filter_map(async |result| result.err())
        .flat_map(stream::iter)
        .collect::<Vec<_>>()
        .await;
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}

pub(crate) async fn reconcile(on: Endpoint<'_>, home: &Path, name: &str, changes: &[Change], loaded: &BTreeMap<JobKey, Shown>) -> Result<(), NEVec<SupervisorError>> {
    changes.iter().find_map(Change::obstruction).map_or(Ok(()), Err)?;
    let affected = changes.iter().filter(|change| !matches!(change.act, Act::Unchanged | Act::Blocked(_))).map(|change| (change.job.scope, change.paths().cloned()));
    let scopes = zirbana_document::error::grouped::<_, _, BTreeSet<_>>(affected)
        .into_iter()
        .map(|(scope, stated)| {
            let scoped = EngineHome::new(scope, home);
            let uploads = scoped.path(Location::Uploads { name });
            let active = loaded.get(&JobKey::new(name.to_owned(), scope)).is_some_and(|shown| match shown.activity {
                Some(crate::jobs::Activity::Active | crate::jobs::Activity::Activating | crate::jobs::Activity::Reloading) => true,
                Some(_) => false,
                None => match os(on) {
                    Os::Macos => shown.status != Status::Unloaded,
                    Os::Linux => matches!(shown.status, Status::Running { .. }),
                },
            });
            let timer = stated.iter().any(|path| Kind::of(path) == Some(Kind::Timer));
            let extras = match (os(on), timer) {
                (Os::Linux, true) => timer_paths(&folder(Os::Linux, scoped), name).chain([scoped.path(Location::Environment { name })]).collect(),
                (platform, _) => link(platform, scoped, name).into_iter().collect::<Vec<_>>(),
            };
            let paths = stated.into_iter().chain(extras).chain([uploads]).collect();
            (scope, Unit { active, timer, paths })
        })
        .collect::<BTreeMap<_, _>>();
    match scopes.last_key_value() {
        None => Ok(()),
        Some((&owner, _)) => {
            let journal = receipt(EngineHome::new(owner, home), name)?;
            let settle = async |endpoint| match contents(endpoint, owner, [journal.as_path()]).await?.remove(&journal) {
                Some(bytes) => {
                    let intent = intent(endpoint, home, &journal, &bytes, owner)?;
                    intent.settle(endpoint, journal.clone(), owner).await?;
                    Ok::<_, NEVec<SupervisorError>>(matches!(intent.phase, Phase::Applied))
                }
                None => Ok(false),
            };
            let mut pending = Intent { name: name.to_owned(), phase: Phase::Preparing, scoped_staging: true, scopes };
            pending.restrict(on, home, &journal, owner)?;
            pending.write(on, &journal, owner).await?;
            let outcome = async {
                for (&scope, Unit { paths, .. }) in &pending.scopes {
                    Native::Stage.apply(on, scope, Some(owner), paths).await?;
                }
                pending.phase = Phase::Applying;
                pending.write(on, &journal, owner).await?;
                for change in changes {
                    change.enact(on, home).await?;
                }
                pending.phase = Phase::Applied;
                pending.write(on, &journal, owner).await
            }
            .await
            .map_err(NEVec::new);
            let transport = |error: &SupervisorError| match error {
                SupervisorError::Ssh(error) => error.is_transport_loss() || matches!(error, SshError::Unended { .. }),
                _ => false,
            };
            let recovery = match (on, outcome.as_ref()) {
                (Endpoint::Machine(connection), Err(errors)) if errors.iter().any(transport) => match connection.reconnect().await {
                    Ok(fresh) => settle(Endpoint::Machine(&fresh)).await,
                    Err(error) => Err(NEVec::new(SupervisorError::from(error))),
                },
                (_, result) => {
                    let settled = match result {
                        Ok(()) => pending.settle(on, journal.clone(), owner).await.map(|()| true),
                        Err(_) => settle(on).await,
                    };
                    match (on, settled) {
                        (Endpoint::Machine(connection), Err(mut errors)) if errors.iter().any(transport) => match connection.reconnect().await {
                            Ok(fresh) => settle(Endpoint::Machine(&fresh)).await,
                            Err(error) => {
                                errors.extend([SupervisorError::from(error)]);
                                Err(errors)
                            }
                        },
                        (_, settled) => settled,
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
    }
}

fn receipt(home: EngineHome<'_>, name: &str) -> Result<PathBuf, SupervisorError> {
    let folder = home.path(Location::Directory(Directory::Daemons));
    let label = name.split('.').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'@')));
    label.then(|| folder.join(format!(".{name}.receipt"))).ok_or_else(|| SupervisorError::ForeignReceipt { path: PathBuf::from(name) })
}

fn intent(on: Endpoint<'_>, home: &Path, file: &Path, bytes: &[u8], owner: Scope) -> Result<Intent, SupervisorError> {
    let pending: Intent = zirbana_document::wire::read(bytes).map_err(|source| SupervisorError::Undecoded { call: Call::Receipt { path: file.to_owned() }, source })?;
    pending.restrict(on, home, file, owner)?;
    Ok(pending)
}
