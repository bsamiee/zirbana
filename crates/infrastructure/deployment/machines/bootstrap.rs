use core::num::NonZero;
use std::collections::BTreeSet;
use std::env;
use std::path::PathBuf;

use hex::FromHex;
use itertools::Itertools;
use oci_spec::image::Arch;
use tokio::sync::OnceCell;
use zirbana::daemon::Scope;
use zirbana::names::Name;
use zirbana::project::Version;
use zirbana_filesystem::Download;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_service_manager::supervision;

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

pub(crate) async fn install_local(host: &Host, installations: Vec<Installation>) -> Result<(), DeploymentError> {
    if installations.is_empty() {
        return Ok(());
    }
    let services = manager(Machine::Local, &host.home);
    for planned in installations {
        let scope = match planned.timer.service.scope {
            supervision::Scope::User => Scope::User,
            supervision::Scope::System => Scope::System,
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
                            let privilege = timer.service.scope.into();
                            Machine::Local.upload(&host.engine.path, &home.path(Location::Engine { version: &version }), 0o755, privilege).await?;
                            Machine::Local.link(version.as_ref(), &current_engine(home), privilege).await?;
                        }
                        services.apply_change(&timer).await?;
                    }
                    Ok(())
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
                    if !portable {
                        machine.install(&Download { url: &format!("{release}/{asset_name}"), sha256: expected }, &copy, privilege).await?;
                    } else if machine.digests([copy.as_path()], true, privilege).await?.get(&copy) != Some(&expected) {
                        machine.upload(&engine.path, &copy, 0o755, privilege).await?;
                    }
                    machine.link(installed.as_ref(), &current_engine(home), privilege).await?;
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
