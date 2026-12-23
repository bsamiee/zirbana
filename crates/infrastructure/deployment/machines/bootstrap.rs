use core::num::NonZero;
use std::env;
use std::ffi::OsStr;
use std::path::PathBuf;

use oci_spec::image::Arch;
use tokio::io::AsyncReadExt;
use zirbana::daemon::{Daemon, Scope};
use zirbana::names::Name;
use zirbana::project::Version;
use zirbana_filesystem::locks::Access;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::WriteOptions;
use zirbana_ssh::commands::Process;

use super::daemons::{manager, scope_of};
use crate::DeploymentError;
use crate::development::cleanup::{self, Installation};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Engine, Host, lock};

// --- [VALUES] --------------------------------------------------------------------------

const CURRENT: &str = "current";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub(crate) fn engine_path(home: EngineHome<'_>) -> PathBuf { home.path(Location::Engine { version: CURRENT }) }

pub(crate) fn current_engine(home: EngineHome<'_>) -> PathBuf { home.path(Location::Directory(Directory::Engine)).join(CURRENT) }

async fn select(machine: &Machine, home: EngineHome<'_>, version: &str) -> Result<(), DeploymentError> {
    let link = current_engine(home);
    let command = ["ln", "-sfn", "--", version].map(OsStr::new).into_iter().chain([link.as_os_str()]);
    Ok(machine.exec(command, &[], scope_of(home.scope()).into()).await.map(drop)?)
}

pub(crate) async fn install_local<K, O>(host: &Host, installations: Vec<Installation>, daemons: &[Daemon<K, Scope, O>], prefix: &str) -> Result<(), DeploymentError> {
    if installations.is_empty() {
        return Ok(());
    }
    let services = manager(Machine::Local, &host.home);
    let _holding = lock(EngineHome::User(&host.home).path(Location::InstallLock), Access::Exclusive).await?;
    for planned in installations {
        let scope = match planned.timer.service.scope {
            zirbana_service_manager::Scope::User => Scope::User,
            zirbana_service_manager::Scope::System => Scope::System,
        };
        let home = EngineHome::new(scope, &host.home);
        services.recover(&cleanup::service_name(home), NonZero::<usize>::MIN).await?;
        for Installation { version, differs, timer } in cleanup::installations(&host.home, &host.engine, [scope]).await? {
            if differs {
                let options = WriteOptions { mode: 0o755, privilege: timer.service.scope.into(), create_new: false };
                Machine::Local.upload(&host.engine.path, &home.path(Location::Engine { version: &version }), options).await?;
                select(&Machine::Local, home, &version).await?;
            }
            services.apply_change(&timer).await?;
        }
        cleanup::record_log_limits(home, daemons, prefix).await?;
    }
    Ok(())
}

pub(crate) async fn install_remote(connection: &zirbana_ssh::Client, target: &Name, engine: &Engine, scope: Scope) -> Result<(), DeploymentError> {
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
    let machine = &Machine::from(connection.clone());
    let (home, architecture) = destination(machine, target).await?;
    let (local, cpu) = match architecture {
        Arch::Amd64 => ("x86_64", "x64"),
        Arch::ARM64 => ("aarch64", "arm64"),
        other => return Err(DeploymentError::Unsupported { target: target.clone(), reason: format!("no engine release for {other}") }),
    };
    let portable = cfg!(target_feature = "crt-static") && local == env::consts::ARCH;
    (portable || engine.version == Version::VERSION).ok_or_else(|| {
        let reason = format!("an engine built from source runs on another host as a static build alone, built with `--target {local}-unknown-linux-musl`");
        DeploymentError::Unsupported { target: target.clone(), reason }
    })?;
    let scoped = EngineHome::new(scope, &home);
    let copy = scoped.path(Location::Engine { version: &engine.version });
    let privilege = Privilege::from(scope_of(scope));
    let _holding = lock_remote(connection, scoped).await?;
    let test = [OsStr::new("sh"), OsStr::new("-c"), OsStr::new(r#"test -f "$1" && test -x "$1""#), OsStr::new("sh"), copy.as_os_str()];
    let present = machine.run(test, &[], privilege).await?;
    match present.status {
        0 => (),
        1 if portable => machine.upload(&engine.path, &copy, WriteOptions { mode: 0o755, privilege, create_new: false }).await?,
        1 => {
            let asset = format!("{}/releases/download/v{}/zirbana-linux-{cpu}", env!("CARGO_PKG_REPOSITORY"), Version::VERSION);
            let arguments = ["sh", "-c", ACQUIRE, "sh"].map(OsStr::new).into_iter().chain([copy.as_os_str(), OsStr::new(Version::VERSION), OsStr::new(&asset)]);
            machine.exec(arguments, &[], privilege).await?;
        }
        _ => drop(machine.require_success(present, || format!("test -x {}", copy.display()))?),
    }
    select(machine, scoped, &engine.version).await?;
    let services = manager(machine.clone(), &home);
    services.recover(&cleanup::service_name(scoped), NonZero::<usize>::MIN).await?;
    let timer = services.plan_schedule(&cleanup::timer(&services, scoped)?).await?;
    Ok(services.apply_change(&timer).await?)
}

pub(super) async fn lock_remote(connection: &zirbana_ssh::Client, home: EngineHome<'_>) -> Result<Process, DeploymentError> {
    const HOLD: &str = r#"mkdir -p -- "${1%/*}" && exec flock -- "$1" sh -c 'echo; exec cat'"#;
    let elevated: &[&str] = match home {
        EngineHome::System if connection.user() != "root" => &["sudo", "-n"],
        EngineHome::System | EngineHome::User(_) => &[],
    };
    let path = home.path(Location::InstallLock);
    let words = elevated.iter().copied().chain(["sh", "-c", HOLD, "sh"]).map(OsStr::new).chain([path.as_os_str()]);
    let mut holding = connection.process(words).await?.fail_on_exit_status();
    holding.read_u8().await?;
    Ok(holding)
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
