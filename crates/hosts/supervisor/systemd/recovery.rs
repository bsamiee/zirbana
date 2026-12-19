use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Either;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana_document::{Scope, grouped};
use zirbana_plan::{EngineHome, Own, kept};

use super::{changed, drop_ins, link, managed, reset, systemctl};
use crate::control::{command, ran, succeeded};
use crate::daemon::{Act, Change, Shown, Status};
use crate::{Endpoint, SupervisorError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn reconcile(connection: &zirbana_ssh::Connection, home: &Path, name: &str, changes: &[Change], loaded: &BTreeMap<(String, Scope), Shown>) -> Result<(), NEVec<SupervisorError>> {
    const STAGE: &str = r#"
        set -e
        mkdir -p -- "${path%/*}"
        mkdir -- "$staged"
        if test -e "$path" || test -L "$path"; then
            mv -T -- "$path" "$staged/previous"
        else
            touch -- "$staged/absent"
        fi
    "#;
    const RESTORE: &str = r#"
        if test -e "$staged/previous" || test -L "$staged/previous"; then
            rm -rf -- "$path" && mv -T -- "$staged/previous" "$path" && rmdir -- "$staged" || status=$?
        elif test -e "$staged/absent"; then
            rm -rf -- "$path" && rm -rf -- "$staged" || status=$?
        elif test -d "$staged"; then
            rmdir -- "$staged" || status=$?
        fi
    "#;
    const DISCARD: &str = r#"rm -rf -- "$staged" || status=$?"#;
    let affected = changes.iter().filter_map(|Change { scope, act, .. }| {
        let listed = match act {
            Act::Load(files) | Act::Reload(files) | Act::Write(files) => Either::Left(files.keys()),
            Act::Remove(paths) => Either::Right(paths.iter()),
            Act::Unchanged => return None,
        };
        Some((*scope, listed.cloned()))
    });
    let rows = grouped::<_, _, BTreeSet<_>>(affected)
        .into_iter()
        .map(|(scope, stated)| {
            let scoped = EngineHome::new(scope, home);
            let uploads = kept(scoped, Own::Uploads { name });
            let overrides = drop_ins(scoped, name);
            let active = loaded.get(&(name.to_owned(), scope)).is_some_and(|shown| matches!(shown.status, Status::Running { .. }));
            let owned = stated.into_iter().chain(link(zirbana_document::Os::Linux, scoped, name)).chain([uploads, overrides]).collect::<BTreeSet<_>>();
            ((active, scope), owned)
        })
        .collect::<BTreeMap<_, _>>();
    if rows.is_empty() {
        return Ok(());
    }
    let endpoint = Endpoint::Machine(connection);
    let identified = zirbana_ssh::succeeded(connection, ["cat", "/proc/sys/kernel/random/uuid"], &[]).await.map_err(SupervisorError::from)?;
    let identity = String::from_utf8_lossy(&identified);
    let run = async |target: Endpoint<'_>, scope: Scope, owned: &BTreeSet<PathBuf>, operation: &str| {
        let script = format!(
            r#"transaction=$1; shift; index=0; status=0; for path do
            index=$((index + 1)); staged="${{path%/*}}/.zirbana-$transaction-$index"
            {operation}
        done; exit "$status""#
        );
        succeeded(target, ran(target, command(target, scope, "sh").args(["-c", &script, "sh", identity.trim_ascii()]).args(owned), &[]).await?).map(drop)
    };
    let prepared = stream::iter(&rows).then(async |(&(_, scope), owned)| run(endpoint, scope, owned, STAGE).await).collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>().ok();
    let staged = prepared.is_ok();
    let outcome = match prepared {
        Ok(_) => stream::iter(changes).map(Ok).try_for_each(async |change| changed(endpoint, home, change).await).await.map_err(NEVec::new),
        Err(errors) => Err(errors),
    };
    let operation = if outcome.is_ok() { DISCARD } else { RESTORE };
    let unit = format!("{name}.service");
    let settle = async |target: Endpoint<'_>| {
        stream::iter(&rows)
            .then(async |(&(active, scope), owned)| {
                run(target, scope, owned, operation).await?;
                if outcome.is_err() && staged && (active || managed(target, scope).await?) {
                    succeeded(target, ran(target, systemctl(target, scope, scope).arg("daemon-reload"), &[]).await?)?;
                    if active {
                        reset(target, scope, &unit).await?;
                    }
                    let action = if active { "restart" } else { "stop" };
                    let (invocation, answer) = ran(target, systemctl(target, scope, scope).args([action, &unit]), &[]).await?;
                    match (action, answer.status) {
                        ("stop", 5) => Ok(()),
                        _ => succeeded(target, (invocation, answer)).map(drop),
                    }
                } else {
                    Ok(())
                }
            })
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Validated<Vec<_>, _>>()
            .ok()
            .map(drop)
    };
    let interrupted = |error: &SupervisorError| matches!(error, SupervisorError::Ssh(zirbana_ssh::SshError::Ssh(_) | zirbana_ssh::SshError::Signalled { .. } | zirbana_ssh::SshError::Unended { .. }));
    let reconnected = async || {
        let fresh = zirbana_ssh::again(connection).await.map_err(|error| NEVec::new(SupervisorError::from(error)))?;
        settle(Endpoint::Machine(&fresh)).await
    };
    let settled = match outcome.as_ref() {
        Err(errors) if errors.iter().any(interrupted) => reconnected().await,
        _ => match settle(endpoint).await {
            Err(mut errors) if outcome.is_ok() && errors.iter().any(interrupted) => match reconnected().await {
                Ok(()) => Ok(()),
                Err(retry) => {
                    errors.extend(retry);
                    Err(errors)
                }
            },
            result => result,
        },
    };
    match (outcome, settled) {
        (result, Ok(())) | (Ok(()), result) => result,
        (Err(mut failed), Err(recovery)) => {
            failed.extend(recovery);
            Err(failed)
        }
    }
}
