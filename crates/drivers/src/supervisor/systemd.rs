use core::iter;
use core::num::ParseIntError;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Output;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::process::Command;
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::supervisor::{self, Act, Change, Status, folder};
use zirbana_types::{Os, Scope};

use super::{Observed, On, command, laid, ran, removed, succeeded};
use crate::{Call, DriverError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observed(on: On<'_>, home: &Path, prefix: &str, mut held: BTreeMap<PathBuf, Vec<u8>>) -> Result<Observed, DriverError> {
    async fn ceiling(on: On<'_>) -> Result<Option<u64>, DriverError> {
        #[derive(Deserialize)]
        struct Limited {
            #[serde(rename = "LimitNOFILE")]
            limit: String,
        }
        let answer = ran(on, command(on, Scope::User, "sh").args(["-c", r#"exec systemctl show --property=LimitNOFILE "user@$(id -u).service""#]), &[]).await?;
        let spoken = answer.0.clone();
        let Limited { limit } = decoded(&spoken, &succeeded(answer)?)?;
        #[cfg_attr(
            dylint_lib = "rasm_lints",
            expect(discarded_error, reason = "systemd prints `infinity` where the user manager holds no hard limit, the one value of the property that is no number")
        )]
        let ceiling = match limit.parse::<u64>() {
            Ok(hard) => Ok(Some(hard)),
            Err(ParseIntError { .. }) => Ok(None),
        };
        ceiling
    }

    fn decoded<T>(command: &str, output: &Output) -> Result<T, DriverError>
    where T: DeserializeOwned {
        let pairs = String::from_utf8_lossy(&output.stdout).lines().filter_map(|line| line.split_once('=')).map(|(key, value)| (key.to_owned(), Value::String(value.to_owned()))).collect();
        serde_path_to_error::deserialize(Value::Object(pairs)).map_err(|source| DriverError::Undecoded { call: Call::Command { command: command.to_owned() }, source })
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "lowercase")]
    enum Answer {
        Yes,
        No,
    }
    #[derive(Deserialize)]
    struct Shown {
        #[serde(rename = "NeedDaemonReload")]
        reload: Answer,
        #[serde(rename = "DropInPaths")]
        drop_ins: String,
    }
    let (mut loaded, mut nofile, service) = (BTreeMap::new(), None, OsStr::new("service"));
    for scope in [Scope::User, Scope::System] {
        if !managed(on, scope).await? {
            continue;
        }
        let mine = folder(Os::Linux, scope, home);
        let listed = units(on, scope, &format!("{prefix}*.service")).await?.iter().filter_map(|unit| Some(Path::new(unit).file_stem()?.to_str()?.to_owned())).collect::<BTreeSet<_>>();
        let filed = held.keys().filter(|path| path.parent() == Some(mine.as_path()) && path.extension() == Some(service));
        let filed = filed.filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned())).collect::<BTreeSet<_>>();
        for name in &listed | &filed {
            let (command, output) = shown(on, scope, &name).await?;
            let Shown { reload, drop_ins } = decoded(&command, &output)?;
            let edited = drop_ins.split_whitespace().map(Path::new).any(|path| path.starts_with(&mine));
            let differs = match reload {
                Answer::Yes => true,
                Answer::No => edited,
            };
            if differs {
                held.remove(&mine.join(format!("{name}.service")));
            }
            if listed.contains(&name) {
                let read = supervisor::status(Os::Linux, &name, output.status.code().unwrap_or(-1), &String::from_utf8_lossy(&output.stdout))?;
                loaded.insert((name, scope), read);
            }
        }
        nofile = match scope {
            Scope::User => ceiling(on).await?,
            Scope::System => nofile,
        };
    }
    Ok(Observed { held, loaded, nofile })
}

pub(super) async fn status(on: On<'_>, scope: Scope, name: &str) -> Result<Status, DriverError> {
    let (_, output) = shown(on, scope, name).await?;
    Ok(supervisor::status(Os::Linux, name, output.status.code().unwrap_or(-1), &String::from_utf8_lossy(&output.stdout))?)
}

pub(super) async fn timed(on: On<'_>, scope: Scope, name: &str) -> Result<Option<bool>, DriverError> {
    if !managed(on, scope).await? {
        return Ok(None);
    }
    let timer = format!("{name}.timer");
    for state in ["is-active", "is-enabled"] {
        let (command, output) = ran(on, systemctl(on, scope, Scope::User).args([state, "--quiet", &timer]), &[]).await?;
        match output.status.code() {
            Some(0) => {}
            Some(1 | 3 | 4) => return Ok(Some(false)),
            Some(_) | None => return Err(DriverError::Failed { command, output }),
        }
    }
    Ok(Some(true))
}

pub(super) async fn changed(on: On<'_>, home: &Path, change: &Change) -> Result<(), DriverError> {
    let Change { name, scope, act, upload: _, ready: _ } = change;
    let (written, removal) = match act {
        Act::Load(files) | Act::Reload(files) | Act::Write(files) => (Some(files), None),
        Act::Remove(paths) => (None, Some(paths)),
        Act::Unchanged => return Ok(()),
    };
    let timer = OsStr::new("timer");
    let ticking = iter::chain(written.into_iter().flat_map(BTreeMap::keys), removal.into_iter().flatten()).any(|path| path.extension() == Some(timer));
    let unit = format!("{name}.{}", if ticking { "timer" } else { "service" });
    let running = match act {
        Act::Load(_) | Act::Reload(_) => true,
        Act::Write(_) | Act::Remove(_) | Act::Unchanged => managed(on, *scope).await?,
    };
    let (done, stopped): (&[i32], &[i32]) = (&[0], &[0, 5]);
    let steps: &[(&[&str], &[i32])] = match (act, ticking) {
        (Act::Write(_) | Act::Remove(_), _) if !running => &[],
        (Act::Load(_), false) => &[(&["revert", &unit], done), (&["daemon-reload"], done), (&["reenable", &unit], done), (&["restart", &unit], done)],
        (Act::Reload(_), false) => &[(&["revert", &unit], done), (&["daemon-reload"], done), (&["reenable", &unit], done), (&["reset-failed", &unit], done), (&["restart", &unit], done)],
        (Act::Write(_), false) => &[(&["revert", &unit], done), (&["daemon-reload"], done), (&["reenable", &unit], done)],
        (Act::Remove(_), false) => &[(&["stop", &unit], stopped)],
        (Act::Load(_), true) => &[(&["daemon-reload"], done), (&["enable", "--now", &unit], done)],
        (Act::Reload(_), true) => &[(&["daemon-reload"], done), (&["restart", &unit], done)],
        (Act::Write(_), true) | (Act::Unchanged, _) => &[],
        (Act::Remove(_), true) => &[(&["disable", "--now", &unit], done)],
    };
    if let Some(files) = written {
        laid(on, home, change, files).await?;
    }
    for (arguments, accepted) in steps {
        let (command, output) = ran(on, systemctl(on, *scope, *scope).args(*arguments), &[]).await?;
        if !output.status.code().is_some_and(|code| accepted.contains(&code)) {
            return Err(DriverError::Failed { command, output });
        }
    }
    let Some(paths) = removal else { return Ok(()) };
    removed(on, *scope, iter::chain(paths.iter().cloned(), [kept(*scope, home, Own::Uploads { name })])).await?;
    if !running {
        return Ok(());
    }
    succeeded(ran(on, systemctl(on, *scope, *scope).arg("daemon-reload"), &[]).await?)?;
    if !units(on, *scope, &unit).await?.is_empty() {
        succeeded(ran(on, systemctl(on, *scope, *scope).args(["reset-failed", &unit]), &[]).await?)?;
    }
    Ok(())
}

async fn managed(on: On<'_>, scope: Scope) -> Result<bool, DriverError> {
    let manager = match scope {
        Scope::User => r#"test -e "/run/user/$(id -u)/systemd/private""#,
        Scope::System => "test -e /run/systemd/system",
    };
    let (command, output) = ran(on, command(on, Scope::User, "sh").args(["-c", manager]), &[]).await?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        Some(_) | None => Err(DriverError::Failed { command, output }),
    }
}

async fn units(on: On<'_>, scope: Scope, pattern: &str) -> Result<BTreeSet<String>, DriverError> {
    #[derive(Deserialize)]
    struct Unit {
        unit: String,
    }
    let (command, output) = ran(on, systemctl(on, scope, Scope::User).args(["list-units", "--all", "--output=json", pattern]), &[]).await?;
    let listed = succeeded((command.clone(), output))?;
    let units = serde_path_to_error::deserialize::<_, Vec<Unit>>(&mut serde_json::Deserializer::from_slice(&listed.stdout))
        .map_err(|source| DriverError::Undecoded { call: Call::Command { command }, source })?;
    Ok(units.into_iter().map(|Unit { unit }| unit).collect())
}

async fn shown(on: On<'_>, scope: Scope, name: &str) -> Result<(String, Output), DriverError> {
    let properties = "--property=MainPID,ExecMainCode,ExecMainStatus,NeedDaemonReload,DropInPaths";
    ran(on, systemctl(on, scope, Scope::User).args(["show", properties]).arg(format!("{name}.service")), &[]).await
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
