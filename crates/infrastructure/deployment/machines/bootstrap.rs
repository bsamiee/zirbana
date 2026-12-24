use core::num::NonZero;
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::path::PathBuf;

use hex::FromHex;
use itertools::Itertools;
use oci_spec::image::Arch;
use tokio::sync::OnceCell;
use zirbana::daemon::{Daemon, Scope};
use zirbana::names::Name;
use zirbana::project::Version;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::WriteOptions;

use super::daemons::{manager, scope_of};
use crate::DeploymentError;
use crate::development::cleanup::{self, Installation};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Engine, Host};

// --- [VALUES] --------------------------------------------------------------------------

const CURRENT: &str = "current";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Destination {
    pub(crate) home: PathBuf,
    pub(crate) architecture: Arch,
}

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
    for planned in installations {
        let scope = match planned.timer.service.scope {
            zirbana_service_manager::Scope::User => Scope::User,
            zirbana_service_manager::Scope::System => Scope::System,
        };
        let home = EngineHome::new(scope, &host.home);
        Machine::Local
            .while_locked(
                &home.path(Location::InstallLock),
                scope_of(scope).into(),
                async {
                    services.recover(&cleanup::service_name(home), NonZero::<usize>::MIN).await?;
                    for Installation { version, differs, timer } in cleanup::installations(&host.home, &host.engine, [scope]).await? {
                        if differs {
                            let options = WriteOptions { mode: 0o755, privilege: timer.service.scope.into(), create_new: false };
                            Machine::Local.upload(&host.engine.path, &home.path(Location::Engine { version: &version }), options).await?;
                            select(&Machine::Local, home, &version).await?;
                        }
                        services.apply_change(&timer).await?;
                    }
                    cleanup::record_log_limits(home, daemons, prefix).await
                },
                DeploymentError::from,
            )
            .await?;
    }
    Ok(())
}

pub(crate) fn installation(arch: &str, system: &str, abi: &str, digest: &[u8; 32]) -> String { format!("{}+{arch}-{system}-{abi}.{}", Version::VERSION, hex::encode(digest)) }

pub(crate) async fn install_remote(
    connection: &zirbana_ssh::Client,
    target: &Name,
    destination: &Destination,
    engine: &Engine,
    checksums: &OnceCell<Vec<u8>>,
    scopes: &BTreeSet<Scope>,
) -> Result<Option<String>, DeploymentError> {
    const ACQUIRE: &str = r#"
        set -e
        path=$1 version=$2 release=$3 expected=$4
        mkdir -p -- "${path%/*}"
        staged=$(mktemp "${path%/*}/.engine.XXXXXX")
        trap 'rm -f -- "$staged"' EXIT
        trap 'exit 1' HUP INT TERM
        curl --fail --silent --show-error --location --output "$staged" -- "$release"
        printf '%s  %s\n' "$expected" "$staged" | sha256sum --check --status
        chmod 755 "$staged"
        actual=$("$staged" --version)
        test "$actual" = "zirbana $version" || { printf 'engine version mismatch for %s: got %s, expected zirbana %s\n' "$release" "$actual" "$version" >&2; exit 1; }
        mv -fT -- "$staged" "$path"
    "#;
    if scopes.is_empty() {
        return Ok(None);
    }
    let (local, cpu) = match &destination.architecture {
        Arch::Amd64 => ("x86_64", "x64"),
        Arch::ARM64 => ("aarch64", "arm64"),
        other => return Err(DeploymentError::Unsupported { target: target.clone(), reason: format!("no engine release for {other}") }),
    };
    let portable = cfg!(all(target_os = "linux", target_env = "musl", target_feature = "crt-static")) && local == env::consts::ARCH;
    let source_build = Version::VERSION == "0.0.0" || engine.version != Version::VERSION;
    (portable || !source_build).ok_or_else(|| {
        let reason = format!("an engine built from source runs on another host as a static build alone, built with `--target {local}-unknown-linux-musl`");
        DeploymentError::Unsupported { target: target.clone(), reason }
    })?;
    let machine = &Machine::from(connection.clone());
    let asset_name = format!("zirbana-linux-{cpu}");
    let release = format!("{}/releases/download/v{}", env!("CARGO_PKG_REPOSITORY"), Version::VERSION);
    let expected = if portable {
        *engine.digest().await?
    } else {
        let contents = checksums
            .get_or_try_init(async || {
                let url = format!("{release}/SHA256SUMS");
                machine.exec(["curl", "--fail", "--silent", "--show-error", "--location", "--", &url], &[], Privilege::User).await
            })
            .await?;
        let digest = str::from_utf8(contents)
            .ok()
            .into_iter()
            .flat_map(str::lines)
            .filter_map(|line| {
                let (value, file) = line.split_once("  ")?;
                (file == asset_name).then_some(value)
            })
            .exactly_one()
            .ok()
            .and_then(|value| <[u8; 32]>::from_hex(value).ok());
        digest.ok_or_else(|| DeploymentError::Unsupported { target: target.clone(), reason: format!("release v{} lists no SHA-256 digest for {asset_name}", Version::VERSION) })?
    };
    let installed = installation(local, "linux", "musl", &expected);
    for &scope in scopes {
        let home = EngineHome::new(scope, &destination.home);
        let copy = home.path(Location::Engine { version: &installed });
        let privilege = Privilege::from(scope_of(scope));
        machine
            .while_locked(
                &home.path(Location::InstallLock),
                privilege,
                async {
                    if machine.executable_digest(&copy, privilege).await? != Some(expected) {
                        if portable {
                            machine.upload(&engine.path, &copy, WriteOptions { mode: 0o755, privilege, create_new: false }).await?;
                        } else {
                            let asset = format!("{release}/{asset_name}");
                            let checksum = hex::encode(expected);
                            let arguments = ["sh", "-c", ACQUIRE, "sh"].map(OsStr::new).into_iter().chain([copy.as_os_str(), OsStr::new(Version::VERSION), OsStr::new(&asset), OsStr::new(&checksum)]);
                            machine.exec(arguments, &[], privilege).await?;
                        }
                    }
                    select(machine, home, &installed).await?;
                    let services = manager(machine.clone(), &destination.home);
                    services.recover(&cleanup::service_name(home), NonZero::<usize>::MIN).await?;
                    let timer = services.plan_schedule(&cleanup::timer(&services, home)?).await?;
                    Ok(services.apply_change(&timer).await?)
                },
                DeploymentError::from,
            )
            .await?;
    }
    Ok(Some(installed))
}

pub(crate) async fn destination(machine: &Machine, target: &Name) -> Result<Destination, DeploymentError> {
    let answered = machine.exec(["sh", "-c", r#"printf '%s\n' "$HOME"; exec uname -sm"#], &[], Privilege::User).await?;
    let unsupported =
        || DeploymentError::Unsupported { target: target.clone(), reason: format!("needs a Linux home and a released engine architecture, got {:?}", String::from_utf8_lossy(&answered)) };
    let (home, platform) = str::from_utf8(&answered).ok().and_then(|text| text.split_once('\n')).ok_or_else(unsupported)?;
    let architecture = zirbana_machine::facts::architecture(platform.trim_ascii().strip_prefix("Linux ").ok_or_else(unsupported)?);
    let home = PathBuf::from(home);
    home.is_absolute().then_some(Destination { home, architecture }).ok_or_else(unsupported)
}
