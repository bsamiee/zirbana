use core::num::NonZero;
use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use oci_spec::image::Arch;
use zirbana::daemon::{Daemon, Scope};
use zirbana::host::paths::{Directory, EngineHome, Location};
use zirbana::names::Name;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::WriteOptions;
use zirbana_service_manager::plan::Action;

use super::daemons::{manager, scope_of};
use crate::DeploymentError;
use crate::development::cleanup::{self, Installation};
use crate::host::Host;
use crate::development::sessions::VERSION;

// --- [VALUES] --------------------------------------------------------------------------

const CURRENT: &str = "current";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub(crate) fn engine_path(home: EngineHome<'_>) -> PathBuf { home.path(Location::Engine { version: CURRENT }) }

pub(crate) fn current_engine(home: EngineHome<'_>) -> PathBuf { home.path(Location::Directory(Directory::Engine)).join(CURRENT) }

async fn select(machine: &Machine, home: EngineHome<'_>) -> Result<(), DeploymentError> {
    let link = current_engine(home);
    let command = ["ln", "-sfn", "--", VERSION].map(OsStr::new).into_iter().chain([link.as_os_str()]);
    Ok(machine.exec(command, &[], scope_of(home.scope()).into()).await.map(drop)?)
}

pub(crate) async fn install_local<K, O>(host: &Host, installations: Vec<Installation>, daemons: &[Daemon<K, Scope, O>], prefix: &str) -> Result<(), DeploymentError> {
    let services = manager(Machine::Local, &host.home);
    for Installation { differs, timer, .. } in installations {
        let scope = timer.service.scope;
        let home = match scope {
            zirbana_service_manager::Scope::User => EngineHome::User(&host.home),
            zirbana_service_manager::Scope::System => EngineHome::System,
        };
        if differs {
            let options = WriteOptions { mode: 0o755, privilege: scope.into(), create_new: false };
            Machine::Local.upload(&host.engine, &home.path(Location::Engine { version: VERSION }), options).await?;
            select(&Machine::Local, home).await?;
        }
        if !matches!(timer.action, Action::Unchanged) {
            services.apply_change(&timer).await?;
        }
        cleanup::record_log_limits(home, daemons, prefix).await?;
    }
    Ok(())
}

pub(crate) async fn install_remote(machine: &Machine, target: &Name, executable: &Path, scope: Scope) -> Result<PathBuf, DeploymentError> {
    const ACQUIRE: &str = r#"
        set -e
        path=$1 version=$2 release=$3
        mkdir -p -- "${path%/*}"
        staged=$(mktemp "${path%/*}/.engine.XXXXXX")
        trap 'rm -f -- "$staged"' EXIT
        trap 'exit 1' HUP INT TERM
        if command -v zirbana >/dev/null && test "$(zirbana --version)" = "zirbana $version"; then
            cp -- "$(command -v zirbana)" "$staged"
        else
            curl --fail --silent --show-error --location --output "$staged" "$release"
        fi
        chmod 755 "$staged"
        mv -fT -- "$staged" "$path"
    "#;
    let (home, architecture) = destination(machine, target).await?;
    let (local, cpu) = match architecture {
        Arch::Amd64 => ("x86_64", "x64"),
        Arch::ARM64 => ("aarch64", "arm64"),
        other => return Err(DeploymentError::Unsupported { target: target.clone(), reason: format!("no engine release for {other}") }),
    };
    let scoped = EngineHome::new(scope, &home);
    let copy = scoped.path(Location::Engine { version: VERSION });
    let privilege = Privilege::from(scope_of(scope));
    let test = [OsStr::new("sh"), OsStr::new("-c"), OsStr::new(r#"test -f "$1" && test -x "$1""#), OsStr::new("sh"), copy.as_os_str()];
    let present = machine.run(test, &[], privilege).await?;
    match present.status {
        0 => (),
        1 if cfg!(target_os = "linux") && local == env::consts::ARCH => machine.upload(executable, &copy, WriteOptions { mode: 0o755, privilege, create_new: false }).await?,
        1 => {
            let asset = format!("{}/releases/download/v{VERSION}/zirbana-linux-{cpu}", env!("CARGO_PKG_REPOSITORY"));
            let arguments = ["sh", "-c", ACQUIRE, "sh"].map(OsStr::new).into_iter().chain([copy.as_os_str(), OsStr::new(VERSION), OsStr::new(&asset)]);
            machine.exec(arguments, &[], privilege).await?;
        }
        _ => drop(machine.require_success(present, || format!("test -x {}", copy.display()))?),
    }
    select(machine, scoped).await?;
    let services = manager(machine.clone(), &home);
    services.recover(&cleanup::service_name(scoped), NonZero::<usize>::MIN).await?;
    let installation = Installation::observe(&services, scoped, false).await?;
    services.apply_change(&installation.timer).await?;
    Ok(copy)
}

pub(crate) async fn destination(machine: &Machine, target: &Name) -> Result<(PathBuf, Arch), DeploymentError> {
    let answered = machine.exec(["sh", "-c", r#"printf '%s\n' "$HOME"; exec uname -sm"#], &[], Privilege::User).await?;
    let unsupported =
        || DeploymentError::Unsupported { target: target.clone(), reason: format!("needs a Linux home and a released engine architecture, got {:?}", String::from_utf8_lossy(&answered)) };
    let (home, platform) = str::from_utf8(&answered).ok().and_then(|text| text.split_once('\n')).ok_or_else(unsupported)?;
    let architecture = match platform.trim_ascii().strip_prefix("Linux ").ok_or_else(unsupported)? {
        "x86_64" => Arch::Amd64,
        "aarch64" => Arch::ARM64,
        architecture => Arch::from(architecture),
    };
    let home = PathBuf::from(home);
    home.is_absolute().then_some((home, architecture)).ok_or_else(unsupported)
}
