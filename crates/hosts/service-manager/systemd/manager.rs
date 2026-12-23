use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::{self, OptionFuture};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use validated::Validated;
use zirbana_machine::Machine;
use zirbana_machine::commands::{CommandOutput, Privilege};

use crate::errors::ServiceError;
use crate::manager::{Manager, ServiceManager};
use crate::schedule::ScheduleStatus;
use crate::service::{FileKind, Scope, ServiceId};
use crate::status::{ActiveState, ProcessState, ServiceStatus};

// --- [VALUES] --------------------------------------------------------------------------

const PROPERTIES: &str = "--property=Id,LoadState,ActiveState,UnitFileState,FragmentPath,MainPID,ExecMainCode,ExecMainStatus,NeedDaemonReload,DropInPaths,NRestarts";

const LINGERING: Duration = Duration::from_secs(10);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CALLS]

pub(super) fn systemctl(scope: Scope, arguments: &[&str]) -> Vec<String> {
    const USER: &str = r#"exec env "XDG_RUNTIME_DIR=/run/user/$(id -u)" systemctl --user "$@""#;
    let program: &[&str] = match scope {
        Scope::User => &["sh", "-c", USER, "sh"],
        Scope::System => &["systemctl"],
    };
    program.iter().chain(arguments).map(|&word| word.to_owned()).collect()
}

pub(super) async fn require(manager: &ServiceManager, command: Vec<String>, by: Scope) -> Result<CommandOutput, ServiceError> {
    let output = manager.machine.run(&command, &[], by.into()).await?;
    Ok(manager.machine.require_success(output, || command.join(" "))?)
}

pub(super) async fn call(manager: &ServiceManager, scope: Scope, arguments: &[&str], accepted: &[u32]) -> Result<(), ServiceError> {
    let command = systemctl(scope, arguments);
    let output = manager.machine.run(&command, &[], scope.into()).await?;
    if accepted.contains(&output.status) { Ok(()) } else { Ok(manager.machine.require_success(output, || command.join(" ")).map(drop)?) }
}

pub(crate) async fn is_running(manager: &ServiceManager, scope: Scope) -> Result<bool, ServiceError> {
    let socket = match scope {
        Scope::User => r#"test -e "/run/user/$(id -u)/systemd/private""#,
        Scope::System => "test -e /run/systemd/system",
    };
    let output = manager.machine.run(["sh", "-c", socket], &[], Privilege::User).await?;
    match output.status {
        0 => Ok(true),
        1 => Ok(false),
        _ => Ok(manager.machine.require_success(output, || socket.to_owned()).map(|_| false)?),
    }
}

pub(super) async fn reset(manager: &ServiceManager, scope: Scope, unit: &str, always: bool) -> Result<(), ServiceError> {
    match units(manager, scope, unit).await?.get(unit) {
        Some(active) if always || *active == ActiveState::Failed => call(manager, scope, &["reset-failed", "--", unit], &[0]).await,
        _ => Ok(()),
    }
}

pub(crate) async fn ensure_linger(manager: &ServiceManager) -> Result<(), ServiceError> {
    if matches!(manager.machine, Machine::Local) || !is_running(manager, Scope::System).await? {
        return Ok(());
    }
    let user = manager.machine.user().await?;
    let lingers = manager.machine.run(["loginctl", "--no-ask-password", "show-user", "--property=Linger", "--value", "--", &user], &[], Privilege::User).await?;
    if (lingers.status, lingers.stdout.trim_ascii()) != (0, b"yes") {
        let enable = ["loginctl", "--no-ask-password", "enable-linger", "--", &user];
        let enabled = manager.machine.run(enable, &[], Privilege::User).await?;
        if enabled.status != 0 {
            manager.machine.exec(enable, &[], Privilege::Root).await?;
        }
    }
    let waiting = async {
        for delay in ExponentialBuilder::default().with_min_delay(LINGERING / 100).with_max_delay(LINGERING / 10).without_max_times().build() {
            if is_running(manager, Scope::User).await? {
                break;
            }
            tokio::time::sleep(delay).await;
        }
        Ok(())
    };
    tokio::time::timeout(LINGERING, waiting).await.map_err(|_| ServiceError::Lingering { service: user.clone() })?
}

// --- [STATUS]

pub(crate) async fn services(
    manager: &ServiceManager,
    prefix: &str,
    files: &BTreeMap<PathBuf, Vec<u8>>,
    limited: bool,
) -> Result<(BTreeMap<ServiceId, ServiceStatus>, Option<u64>, BTreeSet<Scope>), NEVec<ServiceError>> {
    let scoped = async |scope| {
        if !is_running(manager, scope).await? {
            return Ok::<_, ServiceError>((BTreeMap::new(), None, Some(scope)));
        }
        let folder = manager.units(scope);
        let listing = async {
            let loaded = units(manager, scope, &format!("{prefix}*.service")).await?;
            let installed = files.keys().filter(|path| path.parent() == Some(folder.as_path()) && FileKind::of(path) == Some(FileKind::Service));
            show(manager, scope, loaded.into_keys().chain(installed.filter_map(|path| path.file_name()?.to_str().map(str::to_owned))).collect()).await
        };
        let limit = OptionFuture::from((scope == Scope::User && limited).then(|| open_file_limit(manager)));
        let (statuses, limit) = future::join(listing, limit).await;
        Ok((statuses?, limit.transpose()?.flatten(), None))
    };
    let (user, system) = future::join(Box::pin(scoped(Scope::User)), scoped(Scope::System)).await;
    Validated::from(user)
        .map2(Validated::from(system), |(mut services, limit, user_offline), (others, _, system_offline)| {
            services.extend(others);
            (services, limit, [user_offline, system_offline].into_iter().flatten().collect())
        })
        .ok()
}

pub(crate) async fn status(manager: &ServiceManager, scope: Scope, name: &str) -> Result<ServiceStatus, ServiceError> {
    let unit = format!("{name}.service");
    let output = manager.machine.run(systemctl(scope, &["show", PROPERTIES, "--", &unit]), &[], Privilege::User).await?;
    let printed = if output.stdout.is_empty() { &output.stderr } else { &output.stdout };
    decode(name, output.status, &String::from_utf8_lossy(printed))
}

pub(crate) async fn schedule(manager: &ServiceManager, scope: Scope, name: &str) -> Result<Option<ScheduleStatus>, ServiceError> {
    #[derive(Default, Deserialize)]
    struct Elapse {
        next: Option<u64>,
        last: Option<u64>,
    }
    if !is_running(manager, scope).await? {
        return Ok(None);
    }
    let timer = format!("{name}.timer");
    let shown = require(manager, systemctl(scope, &["show", "--property=ActiveState,UnitFileState", "--", &timer]), Scope::User);
    let (shown, elapses, run) = Box::pin(future::join3(shown, listed(manager, scope, ["list-timers", &timer]), status(manager, scope, name))).await;
    let printed = shown?.stdout;
    let output = String::from_utf8_lossy(&printed);
    let timer_properties = properties(&output);
    let Elapse { next, last } = elapses?.pop().unwrap_or_default();
    let [next, last] = [next, last].map(|time| time.filter(|&time| time > 0).and_then(|time| Timestamp::from_microsecond(i64::try_from(time).ok()?).ok()));
    let reads = |key, state| timer_properties.get(key) == Some(&state);
    Ok(Some(ScheduleStatus { active: reads("ActiveState", "active"), enabled: Some(reads("UnitFileState", "enabled")), next, last, last_run: run?.process }))
}

async fn show(manager: &ServiceManager, scope: Scope, units: BTreeSet<String>) -> Result<BTreeMap<ServiceId, ServiceStatus>, ServiceError> {
    if units.is_empty() {
        return Ok(BTreeMap::new());
    }
    let arguments = ["show", PROPERTIES, "--"].into_iter().chain(units.iter().map(String::as_str)).collect::<Vec<_>>();
    let shown = require(manager, systemctl(scope, &arguments), Scope::User).await?;
    let output = String::from_utf8_lossy(&shown.stdout);
    let malformed = |service: String| ServiceError::Status { manager: Manager::Systemd, service, exit: 0, output: output.to_string() };
    let blocks = output.split("\n\n").filter(|block| !block.trim_ascii().is_empty());
    let mut services = blocks
        .map(|block| {
            let unit = properties(block);
            let name = unit.get("Id").and_then(|id| id.strip_suffix(".service")).ok_or_else(|| malformed(units.iter().join(", ")))?;
            read(name, 0, block, &unit).map(|status| (name.to_owned(), status))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    units
        .iter()
        .map(|unit| {
            let name = unit.strip_suffix(".service").unwrap_or(unit);
            services.remove(name).map(|status| (ServiceId::new(name.to_owned(), scope), status)).ok_or_else(|| malformed(name.to_owned()))
        })
        .collect()
}

async fn open_file_limit(manager: &ServiceManager) -> Result<Option<u64>, ServiceError> {
    let printed = manager.machine.exec(["sh", "-c", r#"exec systemctl show --value --property=LimitNOFILE "user@$(id -u).service""#], &[], Privilege::User).await?;
    let output = String::from_utf8_lossy(&printed);
    match output.trim_ascii() {
        "infinity" => Ok(None),
        limit => limit.parse().map(Some).map_err(|_| ServiceError::Status { manager: Manager::Systemd, service: "user manager".to_owned(), exit: 0, output: limit.to_owned() }),
    }
}

async fn units(manager: &ServiceManager, scope: Scope, pattern: &str) -> Result<BTreeMap<String, ActiveState>, ServiceError> {
    #[derive(Deserialize)]
    struct Unit {
        #[serde(rename = "unit")]
        name: String,
        active: ActiveState,
    }
    Ok(listed(manager, scope, ["list-units", pattern]).await?.into_iter().map(|Unit { name, active }| (name, active)).collect())
}

async fn listed<T: DeserializeOwned>(manager: &ServiceManager, scope: Scope, [listing, pattern]: [&str; 2]) -> Result<Vec<T>, ServiceError> {
    let output = require(manager, systemctl(scope, &[listing, "--all", "--output=json", pattern]), Scope::User).await?;
    Ok(manager.machine.decode(&format!("systemctl {listing}"), &output.stdout)?)
}

// --- [DECODING]

pub(crate) fn decode(name: &str, exit: u32, output: &str) -> Result<ServiceStatus, ServiceError> { read(name, exit, output, &properties(output)) }

fn properties(output: &str) -> BTreeMap<&str, &str> { output.lines().filter_map(|line| line.split_once('=')).collect() }

fn read(name: &str, exit: u32, output: &str, properties: &BTreeMap<&str, &str>) -> Result<ServiceStatus, ServiceError> {
    let malformed = || ServiceError::Status { manager: Manager::Systemd, service: name.to_owned(), exit, output: output.to_owned() };
    let load = properties.get("LoadState").copied();
    let pid = properties.get("MainPID").and_then(|text| text.parse::<u32>().ok());
    let code = properties.get("ExecMainCode").and_then(|text| text.parse::<u8>().ok());
    let result = properties.get("ExecMainStatus").and_then(|text| text.parse::<u8>().ok());
    let process = match (exit, load, pid.map(NonZero::new), code, result) {
        (0 | 4, Some("not-found" | "masked"), _, _, _) | (0, _, Some(None), Some(0), Some(_)) => Some(ProcessState::NotLoaded),
        (0, _, Some(Some(pid)), Some(_), Some(_)) => Some(ProcessState::Running { pid }),
        (0, _, Some(None), Some(1), Some(code)) => Some(ProcessState::Exited { code }),
        (0, _, Some(None), Some(2 | 3), Some(signal)) => NonZero::new(signal).map(|signal| ProcessState::Signalled { signal }),
        _ => None,
    }
    .ok_or_else(malformed)?;
    let needs_reload = match properties.get("NeedDaemonReload").copied() {
        Some("yes") => Ok(true),
        Some("no") | None => Ok(false),
        Some(_) => Err(malformed()),
    }?;
    let active = properties.get("ActiveState").map(|value| match *value {
        "active" => ActiveState::Active,
        "activating" => ActiveState::Activating,
        "reloading" | "refreshing" => ActiveState::Reloading,
        "deactivating" => ActiveState::Deactivating,
        "inactive" => ActiveState::Inactive,
        "failed" => ActiveState::Failed,
        _ => ActiveState::Other,
    });
    let enabled = match properties.get("UnitFileState").copied() {
        Some("enabled") => Some(true),
        Some("enabled-runtime" | "disabled" | "static" | "indirect") => Some(false),
        _ => None,
    };
    Ok(ServiceStatus {
        process,
        active,
        enabled,
        restarts: properties.get("NRestarts").and_then(|value| value.parse().ok()),
        needs_reload,
        masked: load == Some("masked"),
        fragment: properties.get("FragmentPath").filter(|path| !path.is_empty()).map(PathBuf::from),
        drop_ins: properties.get("DropInPaths").copied().map_or_else(Vec::new, drop_in_paths),
    })
}

fn drop_in_paths(raw: &str) -> Vec<PathBuf> {
    let mut remaining = raw.trim_ascii();
    iter::from_fn(|| {
        let current = remaining;
        (!current.is_empty()).then(|| {
            let split = current.match_indices(".conf").find_map(|(index, marker)| {
                let end = index + marker.len();
                let after = current.get(end..)?.strip_prefix(' ')?.trim_start_matches(' ');
                after.starts_with('/').then_some((current.get(..end)?, after))
            });
            match split {
                Some((path, next)) => {
                    remaining = next;
                    PathBuf::from(path)
                }
                None => PathBuf::from(mem::take(&mut remaining)),
            }
        })
    })
    .collect()
}
