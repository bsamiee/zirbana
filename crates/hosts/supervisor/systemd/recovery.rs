use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use futures::{StreamExt, stream};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use validated::Validated;
use zirbana_document::host::{Os, Scope};
use zirbana_document::names::Name;
use zirbana_document::process::Start;
use zirbana_plan::folder::{EngineHome, OWN, Own, Subfolder, kept};
use zirbana_ssh::connection::Connection;
use zirbana_ssh::error::SshError;

use super::{drop_ins, link, managed, reset, systemctl};
use crate::endpoint::{command, contents, failed, named, ran, removed, succeeded, wrote};
use crate::jobs::{Act, Change, JobKey, Shown, Status, job_path};
use crate::error::Call;
use crate::endpoint::Endpoint;
use crate::error::SupervisorError;

// --- [JOURNAL] -------------------------------------------------------------------------

#[derive(Clone, Copy, Deserialize, Serialize)]
enum Phase {
    Staging,
    Applying,
    Applied,
}

#[derive(Deserialize, Serialize)]
struct Unit {
    active: bool,
    paths: BTreeSet<PathBuf>,
}

#[serde_as]
#[derive(Deserialize, Serialize)]
struct Intent {
    name: String,
    phase: Phase,
    #[serde_as(serialize_as = "BTreeMap<DisplayFromStr, _>")]
    scopes: BTreeMap<Scope, Unit>,
}

impl Intent {
    fn restrict(&self, home: &Path, file: &Path) -> Result<(), SupervisorError> {
        (receipt(home, &self.name)?.as_path() == file).ok_or_else(|| SupervisorError::ForeignReceipt { path: file.to_owned() })?;
        self.scopes.iter().try_for_each(|(&scope, unit)| {
            let scoped = EngineHome::new(scope, home);
            let name = &self.name;
            let paths = [job_path(Os::Linux, scoped, name, Start::Manual), kept(scoped, Own::Environment { name }), kept(scoped, Own::Uploads { name }), drop_ins(scoped, name)];
            let link = link(Os::Linux, scoped, name);
            let foreign = unit.paths.iter().find(|path| Some(*path) != link.as_ref() && !paths.contains(path));
            foreign.map_or(Ok(()), |path| Err(SupervisorError::ForeignReceipt { path: path.clone() }))
        })
    }

    async fn write(&self, on: Endpoint<'_>, file: &Path) -> Result<(), SupervisorError> {
        let bytes = serde_json::to_vec(self).map_err(|source| SupervisorError::Journal { path: file.to_owned(), source })?;
        match self.phase {
            Phase::Staging => {
                const PUBLISH: &str = r#"
                    set -e
                    directory=${1%/*}
                    mkdir -p -- "$directory"
                    staged=$(mktemp -- "$directory/.${1##*/}.XXXXXX")
                    trap 'rm -f -- "$staged"' EXIT
                    cat > "$staged"
                    test "$(wc -c < "$staged")" -eq "$2"
                    sync "$staged"
                    if ln -T -- "$staged" "$1"; then
                        sync "$directory"
                    elif test -e "$1" || test -L "$1"; then
                        exit 3
                    else
                        exit 1
                    fi"#;
                let size = bytes.len().to_string();
                let arguments = [OsStr::new("-c"), OsStr::new(PUBLISH), OsStr::new("sh"), file.as_os_str(), OsStr::new(&size)];
                let read = ran(on, command(on, Scope::User, "sh").args(arguments), &bytes).await?;
                match read.1.status {
                    0 => Ok(()),
                    3 => Err(SupervisorError::Pending { path: file.to_owned() }),
                    _ => Err(failed(on, read)),
                }
            }
            Phase::Applying | Phase::Applied => wrote(on, Scope::User, file, Permissions::from_mode(0o600), bytes).await,
        }
    }

    async fn settle(&self, on: Endpoint<'_>, file: PathBuf) -> Result<(), NEVec<SupervisorError>> {
        let operation = match self.phase {
            Phase::Applied => Native::Discard,
            Phase::Staging | Phase::Applying => Native::Restore,
        };
        let unit = format!("{}.service", self.name);
        stream::iter(&self.scopes)
            .then(async |(&scope, Unit { active, paths })| {
                operation.apply(on, scope, paths).await?;
                match self.phase {
                    Phase::Applying if *active || managed(on, scope).await? => {
                        succeeded(on, ran(on, systemctl(on, scope, scope).arg("daemon-reload"), &[]).await?)?;
                        let action = match active {
                            true => {
                                reset(on, scope, &unit).await?;
                                "restart"
                            }
                            false => "stop",
                        };
                        let (invocation, answer) = ran(on, systemctl(on, scope, scope).args([action, &unit]), &[]).await?;
                        match (*active, answer.status) {
                            (false, 5) => Ok(()),
                            _ => succeeded(on, (invocation, answer)).map(drop),
                        }
                    }
                    Phase::Applying | Phase::Applied | Phase::Staging => Ok(()),
                }
            })
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Validated<Vec<_>, _>>()
            .ok()?;
        removed(on, Scope::User, [file]).await.map_err(NEVec::new)
    }
}

#[derive(Clone, Copy)]
enum Native {
    Stage,
    Restore,
    Discard,
}

impl Native {
    async fn apply(self, target: Endpoint<'_>, scope: Scope, owned: &BTreeSet<PathBuf>) -> Result<(), SupervisorError> {
        let operation = match self {
            Self::Stage =>
                r#"
                mkdir -p -- "${path%/*}"
                mkdir -- "$staged"
                if test -e "$path" || test -L "$path"; then
                    mv -T -- "$path" "$staged/previous"
                else
                    touch -- "$staged/absent"
                fi"#,
            Self::Restore =>
                r#"
                if test -e "$staged/previous" || test -L "$staged/previous"; then
                    rm -rf -- "$path"
                    mv -T -- "$staged/previous" "$path"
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
            for path do
                staged="${{path%/*}}/.${{path##*/}}.pending"
                {operation}
            done"#
        );
        let arguments = [OsStr::new("-c"), OsStr::new(&script), OsStr::new("sh")];
        succeeded(target, ran(target, command(target, scope, "sh").args(arguments).args(owned), &[]).await?).map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn recover(connection: &Connection, home: &Path, prefix: &str, bound: NonZero<usize>) -> Result<(), NEVec<SupervisorError>> {
    let on = Endpoint::Machine(connection);
    let folder = kept(EngineHome::User(home), Own::In(Subfolder::Daemons));
    let receipts = named(on, &folder, &format!(".{prefix}")).await?;
    let published = receipts.into_iter().filter(|(file, _)| file.extension() == Some(OsStr::new("receipt")));
    let failed = stream::iter(published)
        .map(async |(file, bytes)| intent(home, &file, &bytes)?.settle(on, file).await)
        .buffer_unordered(bound.get())
        .filter_map(async |result| result.err())
        .flat_map(stream::iter)
        .collect::<Vec<_>>()
        .await;
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}

pub(crate) async fn reconcile(connection: &Connection, home: &Path, name: &str, changes: &[Change], loaded: &BTreeMap<JobKey, Shown>) -> Result<(), NEVec<SupervisorError>> {
    changes.iter().find_map(Change::obstruction).map_or(Ok(()), Err)?;
    let affected = changes.iter().filter_map(|Change { job: JobKey { scope, .. }, act, .. }| {
        let listed = match act {
            Act::Load(files) | Act::Reload(files) | Act::Write(files) => itertools::Either::Left(files.keys()),
            Act::Remove(paths) => itertools::Either::Right(paths.iter()),
            Act::Unchanged | Act::Blocked(_) => return None,
        };
        Some((*scope, listed.cloned()))
    });
    let scopes = zirbana_document::error::grouped::<_, _, BTreeSet<_>>(affected)
        .into_iter()
        .map(|(scope, stated)| {
            let scoped = EngineHome::new(scope, home);
            let uploads = kept(scoped, Own::Uploads { name });
            let active = loaded.get(&JobKey::new(name.to_owned(), scope)).is_some_and(|shown| matches!(shown.status, Status::Running { .. }));
            let paths = stated.into_iter().chain(link(Os::Linux, scoped, name)).chain([uploads]).collect();
            (scope, Unit { active, paths })
        })
        .collect::<BTreeMap<_, _>>();
    match scopes.is_empty() {
        true => Ok(()),
        false => {
            let on = Endpoint::Machine(connection);
            let journal = receipt(home, name)?;
            let settle = async |on| match contents(on, [journal.as_path()]).await?.remove(&journal) {
                Some(bytes) => intent(home, &journal, &bytes)?.settle(on, journal.clone()).await,
                None => Ok(()),
            };
            let mut pending = Intent { name: name.to_owned(), phase: Phase::Staging, scopes };
            pending.restrict(home, &journal)?;
            pending.write(on, &journal).await?;
            let outcome = async {
                for (&scope, Unit { paths, .. }) in &pending.scopes {
                    Native::Stage.apply(on, scope, paths).await?;
                }
                pending.phase = Phase::Applying;
                pending.write(on, &journal).await?;
                for change in changes {
                    change.apply(on, home).await?;
                }
                pending.phase = Phase::Applied;
                pending.write(on, &journal).await
            }
            .await
            .map_err(NEVec::new);
            let transport = |error: &SupervisorError| matches!(error, SupervisorError::Ssh(SshError::Ssh(_) | SshError::Signalled { .. } | SshError::Unended { .. }));
            let recovery = match outcome.as_ref() {
                Ok(()) => pending.settle(on, journal.clone()).await,
                Err(errors) if errors.iter().any(transport) => match connection.reconnect().await {
                    Ok(fresh) => settle(Endpoint::Machine(&fresh)).await,
                    Err(error) => Err(NEVec::new(SupervisorError::from(error))),
                },
                Err(_) => settle(on).await,
            };
            match (outcome, recovery) {
                (result, Ok(())) | (Ok(()), result) => result,
                (Err(mut first), Err(other)) => {
                    first.extend(other);
                    Err(first)
                }
            }
        }
    }
}

fn receipt(home: &Path, name: &str) -> Result<PathBuf, SupervisorError> {
    let folder = kept(EngineHome::User(home), Own::In(Subfolder::Daemons));
    name.strip_prefix(OWN).filter(|key| key.split('.').all(Name::holds)).map(|_| folder.join(format!(".{name}.receipt"))).ok_or_else(|| SupervisorError::ForeignReceipt { path: PathBuf::from(name) })
}

fn intent(home: &Path, file: &Path, bytes: &[u8]) -> Result<Intent, SupervisorError> {
    let pending: Intent = zirbana_document::wire::read(bytes).map_err(|source| SupervisorError::Undecoded { call: Call::Receipt { path: file.to_owned() }, source })?;
    pending.restrict(home, file)?;
    Ok(pending)
}
