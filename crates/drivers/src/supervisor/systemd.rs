use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::{StreamExt as _, future, stream};
use nonempty_collections::NEVec;
use serde::{Deserialize, Deserializer, de};
use serde_json::Value;
use tokio::process::Command;
use validated::Validated;
use zirbana_document::{Os, Scope};
use zirbana_plan::{EngineHome, Own, kept};
use zirbana_planner::supervisor::{self, Act, Change, Kind, Shown, State, folder};

use super::{On, command, failed, laid, ran, removed, succeeded};
use crate::{Call, DriverError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Active {
    Failed,
    #[serde(other)]
    Other,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observed(
    on: On<'_>,
    home: &Path,
    prefix: &str,
    held: &BTreeMap<PathBuf, Vec<u8>>,
    bound: NonZero<usize>,
) -> Result<(BTreeMap<(String, Scope), Shown>, Option<u64>), NEVec<DriverError>> {
    async fn ceiling(on: On<'_>) -> Result<Option<u64>, DriverError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum Unlimited {
            Infinity,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Limit {
            Unlimited(Unlimited),
            Hard(#[serde(deserialize_with = "counted")] u64),
        }
        #[derive(Deserialize)]
        struct Limited {
            #[serde(rename = "LimitNOFILE")]
            limit: Limit,
        }
        fn counted<'de, D>(deserializer: D) -> Result<u64, D::Error>
        where D: Deserializer<'de> {
            String::deserialize(deserializer)?.parse().map_err(de::Error::custom)
        }
        let (spoken, answer) = ran(on, command(on, Scope::User, "sh").args(["-c", r#"exec systemctl show --property=LimitNOFILE "user@$(id -u).service""#]), &[]).await?;
        let shown = succeeded(on, (spoken.clone(), answer))?;
        let pairs = String::from_utf8_lossy(&shown.stdout).lines().filter_map(|line| line.split_once('=')).map(|(key, value)| (key.to_owned(), Value::String(value.to_owned()))).collect();
        let Limited { limit } = serde_path_to_error::deserialize(Value::Object(pairs)).map_err(|source| DriverError::Undecoded { call: Call::Command { command: spoken }, source })?;
        Ok(match limit {
            Limit::Unlimited(Unlimited::Infinity) => None,
            Limit::Hard(hard) => Some(hard),
        })
    }
    let scoped = async |scope: Scope| -> Result<(Vec<(String, Scope)>, Option<u64>), DriverError> {
        if !managed(on, scope).await? {
            return Ok((Vec::new(), None));
        }
        let mine = folder(Os::Linux, EngineHome::new(scope, home));
        let units = units(on, scope, &format!("{prefix}*.service")).await?;
        let listed = units.keys().filter_map(|unit| Some(Path::new(unit).file_stem()?.to_str()?.to_owned()));
        let filed = held.keys().filter(|path| path.parent() == Some(mine.as_path()) && matches!(Kind::of(path), Some(Kind::Service)));
        let names = iter::chain(listed, filed.filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned()))).collect::<BTreeSet<_>>();
        let nofile = match scope {
            Scope::User => ceiling(on).await?,
            Scope::System => None,
        };
        Ok((names.into_iter().map(|name| (name, scope)).collect(), nofile))
    };
    let (user, system) = future::join(scoped(Scope::User), scoped(Scope::System)).await;
    let (names, nofile) = Validated::from(user).map2(Validated::from(system), |(user, nofile), (system, _)| (iter::chain(user, system), nofile)).ok()?;
    let read = stream::iter(names).map(async |(name, scope)| shown(on, scope, &name).await.map(|answer| ((name, scope), answer)));
    let loaded = read.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()?;
    Ok((loaded, nofile))
}

pub(super) async fn shown(on: On<'_>, scope: Scope, name: &str) -> Result<Shown, DriverError> {
    let properties = "--property=MainPID,ExecMainCode,ExecMainStatus,NeedDaemonReload,DropInPaths";
    let (_, answer) = ran(on, systemctl(on, scope, Scope::User).args(["show", properties]).arg(format!("{name}.service")), &[]).await?;
    Ok(supervisor::shown(Os::Linux, name, answer.status, &String::from_utf8_lossy(&answer.stdout))?)
}

pub(super) async fn timed(on: On<'_>, scope: Scope, name: &str) -> Result<Option<State>, DriverError> {
    if !managed(on, scope).await? {
        return Ok(None);
    }
    let timer = format!("{name}.timer");
    for state in ["is-active", "is-enabled"] {
        let (command, answer) = ran(on, systemctl(on, scope, Scope::User).args([state, "--quiet", &timer]), &[]).await?;
        match answer.status {
            1 | 3 | 4 => return Ok(Some(State::Unloaded)),
            _ => succeeded(on, (command, answer)).map(drop)?,
        }
    }
    Ok(Some(State::Loaded))
}

pub(super) async fn changed(on: On<'_>, home: &Path, change: &Change) -> Result<(), DriverError> {
    let Change { name, scope, act, upload: _, ready: _ } = change;
    let (written, removal) = match act {
        Act::Load(files) | Act::Reload { files, within: _ } | Act::Write(files) => (Some(files), None),
        Act::Remove { paths, within: _ } => (None, Some(paths)),
        Act::Unchanged => return Ok(()),
    };
    let mut kinds = iter::chain(written.into_iter().flat_map(BTreeMap::values).map(|file| Some(file.kind)), removal.into_iter().flatten().map(|path| Kind::of(path)));
    let ticking = kinds.any(|kind| matches!(kind, Some(Kind::Timer)));
    let unit = format!("{name}.{}", if ticking { "timer" } else { "service" });
    let running = match act {
        Act::Load(_) | Act::Reload { files: _, within: _ } => true,
        Act::Write(_) | Act::Remove { paths: _, within: _ } | Act::Unchanged => managed(on, *scope).await?,
    };
    let (done, stopped): (&[u32], &[u32]) = (&[0], &[0, 5]);
    let steps: &[(&[&str], &[u32])] = match (act, ticking) {
        (Act::Write(_) | Act::Remove { paths: _, within: _ }, _) if !running => &[],
        (Act::Load(_) | Act::Reload { files: _, within: _ }, false) => &[(&["revert", &unit], done), (&["daemon-reload"], done), (&["reenable", &unit], done), (&["restart", &unit], done)],
        (Act::Write(_), false) => &[(&["revert", &unit], done), (&["daemon-reload"], done), (&["reenable", &unit], done)],
        (Act::Remove { paths: _, within: _ }, false) => &[(&["stop", &unit], stopped)],
        (Act::Load(_), true) => &[(&["daemon-reload"], done), (&["enable", "--now", &unit], done)],
        (Act::Reload { files: _, within: _ }, true) => &[(&["daemon-reload"], done), (&["restart", &unit], done)],
        (Act::Write(_), true) | (Act::Unchanged, _) => &[],
        (Act::Remove { paths: _, within: _ }, true) => &[(&["disable", "--now", &unit], done)],
    };
    if let Some(files) = written {
        laid(on, home, change, files).await?;
    }
    if let (Act::Reload { files: _, within: _ }, false) = (act, ticking) {
        reset(on, *scope, &unit).await?;
    }
    for (arguments, accepted) in steps {
        let (command, answer) = ran(on, systemctl(on, *scope, *scope).args(*arguments), &[]).await?;
        if !accepted.contains(&answer.status) {
            return Err(failed(on, (command, answer)));
        }
    }
    let Some(paths) = removal else { return Ok(()) };
    removed(on, *scope, iter::chain(paths.iter().cloned(), [kept(EngineHome::new(*scope, home), Own::Uploads { name })])).await?;
    if !running {
        return Ok(());
    }
    succeeded(on, ran(on, systemctl(on, *scope, *scope).arg("daemon-reload"), &[]).await?)?;
    reset(on, *scope, &unit).await
}

async fn managed(on: On<'_>, scope: Scope) -> Result<bool, DriverError> {
    let manager = match scope {
        Scope::User => r#"test -e "/run/user/$(id -u)/systemd/private""#,
        Scope::System => "test -e /run/systemd/system",
    };
    let (command, answer) = ran(on, command(on, Scope::User, "sh").args(["-c", manager]), &[]).await?;
    match answer.status {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(failed(on, (command, answer))),
    }
}

async fn units(on: On<'_>, scope: Scope, pattern: &str) -> Result<BTreeMap<String, Active>, DriverError> {
    #[derive(Deserialize)]
    struct Unit {
        #[serde(rename = "unit")]
        name: String,
        active: Active,
    }
    let (command, answer) = ran(on, systemctl(on, scope, Scope::User).args(["list-units", "--all", "--output=json", pattern]), &[]).await?;
    let listed = succeeded(on, (command.clone(), answer))?;
    let units = serde_path_to_error::deserialize::<_, Vec<Unit>>(&mut serde_json::Deserializer::from_slice(&listed.stdout))
        .map_err(|source| DriverError::Undecoded { call: Call::Command { command }, source })?;
    Ok(units.into_iter().map(|Unit { name, active }| (name, active)).collect())
}

async fn reset(on: On<'_>, scope: Scope, unit: &str) -> Result<(), DriverError> {
    if !units(on, scope, unit).await?.into_values().any(|active| matches!(active, Active::Failed)) {
        return Ok(());
    }
    succeeded(on, ran(on, systemctl(on, scope, scope).args(["reset-failed", unit]), &[]).await?).map(drop)
}

fn systemctl(on: On<'_>, scope: Scope, by: Scope) -> Command {
    const USER: &str = r#"exec env "XDG_RUNTIME_DIR=/run/user/$(id -u)" systemctl --user "$@""#;
    match scope {
        Scope::User => {
            let mut user = command(on, Scope::User, "sh");
            user.args(["-c", USER, "sh"]);
            user
        }
        Scope::System => command(on, by, "systemctl"),
    }
}
