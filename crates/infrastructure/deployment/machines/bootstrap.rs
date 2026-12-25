use core::num::NonZero;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::{env, io};

use futures::future::join_all;
use hex::FromHex;
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::image::Arch;
use tokio::sync::OnceCell;
use zirbana::daemon::Scope;
use zirbana::names::Name;
use zirbana::project::Version;
use zirbana_filesystem::Download;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::{Period, Start};
use zirbana_service_manager::{Manager, Schedule, Service, ServiceError, ServiceId, ServiceManager, Timing};

use super::daemons::{manager, scope_of, service_name};
use crate::DeploymentError;
use crate::host::paths::{Directory, EngineHome, Location, path_digest};
use crate::host::{Engine, Host};
use crate::suppliers::unsupported_by;

// --- [VALUES] --------------------------------------------------------------------------

const CURRENT: &str = "current";

pub(crate) const CLEANUP_INTERVAL: Period = Period::from_mins(NonZero::new(15).unwrap()).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Destination {
    pub(crate) home: PathBuf,
    pub(crate) architecture: Arch,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Installation {
    pub version: String,
    pub scope: Scope,
    pub differs: bool,
    pub timer: Plan,
}

impl Installation {
    async fn observe(services: &ServiceManager, scope: Scope, version: &str, expected: &[u8; 32]) -> Result<Self, NEVec<ServiceError>> {
        let home = EngineHome::new(scope, &services.home);
        let (selected, name, timer) = (engine_path(home), cleanup_name(home), [timer(services, home)?]);
        let differs = services.machine.digests([selected.as_path()], true, scope_of(scope).into()).await.map_err(ServiceError::from)?.get(&selected) != Some(expected);
        Ok(Self { version: version.to_owned(), scope, differs, timer: services.plan(&name, &timer, &services.observe(&name, &timer).await?)? })
    }

    async fn install(
        services: &ServiceManager,
        scope: Scope,
        version: &str,
        expected: &[u8; 32],
        acquire: impl AsyncFnOnce(&Path, Privilege) -> Result<(), MachineError>,
    ) -> Result<(), DeploymentError> {
        let (machine, home, privilege) = (&services.machine, EngineHome::new(scope, &services.home), Privilege::from(scope_of(scope)));
        let installing = async {
            services.recover(&cleanup_name(home), NonZero::<usize>::MIN).await?;
            let Self { differs, timer, .. } = Self::observe(services, scope, version, expected).await?;
            if differs {
                let copy = home.path(Location::Engine { version });
                if machine.digests([copy.as_path()], true, privilege).await?.get(&copy) != Some(expected) {
                    acquire(&copy, privilege).await?;
                }
                machine.link(version.as_ref(), &current_engine(home), privilege).await?;
            }
            Ok(services.apply(&timer, NonZero::<usize>::MIN).await?)
        };
        machine.while_locked(&home.path(Location::InstallLock), privilege, installing, DeploymentError::from).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub(crate) fn engine_path(home: EngineHome<'_>) -> PathBuf { home.path(Location::Engine { version: CURRENT }) }

pub(crate) fn current_engine(home: EngineHome<'_>) -> PathBuf { home.path(Location::Directory(Directory::Engine)).join(CURRENT) }

#[must_use]
pub fn cleanup_name(home: EngineHome<'_>) -> String { service_name(&format!("prune.{}", path_digest(&home.path(Location::Data)))) }

pub fn timer(services: &ServiceManager, home: EngineHome<'_>) -> Result<Service, ServiceError> {
    let id = ServiceId::new(cleanup_name(home), scope_of(home.scope()));
    let text = |path: &Path| path.to_str().map(str::to_owned).ok_or_else(|| ServiceError::from(io::Error::new(io::ErrorKind::InvalidFilename, path.display().to_string())));
    let unit = services.unit_path(&id, Start::Login);
    let (script, owned) = match services.manager {
        Manager::Launchd => (
            r#"test -e "$5" || { rm -f "$1" "$2"; rmdir "$3" "$4"; exec launchctl remove "$0"; }; shift 4; exec "$@""#,
            vec![unit, services.log_path(&id), home.path(Location::Directory(Directory::Logs)), home.path(Location::Data)],
        ),
        Manager::Systemd => (
            r#"test -e "$4" || { systemctl "$1" disable --now "$0.timer"; systemctl "$1" clean --what=state "$0.timer"; rm -f "$2" "$3"; exec systemctl "$1" daemon-reload; }; shift 3; exec "$@""#,
            vec![PathBuf::from(format!("--{}", home.scope())), unit.with_extension("timer"), unit],
        ),
    };
    let selection = match home {
        EngineHome::User(folder) => vec!["--home".to_owned(), text(folder)?],
        EngineHome::System => vec!["--system".to_owned()],
    };
    let paths = owned.iter().map(PathBuf::as_path).chain([engine_path(home).as_path()]).map(text).collect::<Result<Vec<_>, _>>()?;
    let arguments = ["-c".to_owned(), script.to_owned(), id.name.clone()].into_iter().chain(paths).chain(["prune".to_owned()]).chain(selection).collect();
    Ok(Service { id, program: "/bin/sh".to_owned(), arguments, schedule: Some(Schedule { timing: Timing::Interval(CLEANUP_INTERVAL), within: CLEANUP_INTERVAL.into() }), background: true, .. })
}

fn versioned(arch: &str, system: &str, abi: &str, digest: &[u8; 32]) -> String { format!("{}+{arch}-{system}-{abi}.{}", Version::VERSION, hex::encode(digest)) }

async fn local_version(engine: &Engine) -> io::Result<(String, &[u8; 32])> {
    let abi = cfg_select! {
        target_env = "musl" => "musl",
        target_env = "gnu" => "gnu",
        _ => env::consts::FAMILY,
    };
    let digest = engine.digest().await?;
    Ok((versioned(env::consts::ARCH, env::consts::OS, abi, digest), digest))
}

pub(crate) async fn installations(host: &Host, scopes: &BTreeSet<Scope>) -> Result<Vec<Installation>, NEVec<ServiceError>> {
    if scopes.is_empty() {
        return Ok(Vec::new());
    }
    let services = manager(Machine::Local, &host.home);
    let (version, digest) = local_version(&host.engine).await.map_err(ServiceError::from)?;
    let observed = scopes.iter().map(async |&scope| Installation::observe(&services, scope, &version, digest).await);
    let (planned, failed): (Vec<_>, Vec<_>) = join_all(observed).await.into_iter().partition_result();
    NEVec::try_from_vec(failed.into_iter().flatten().collect()).map_or(Ok(planned), Err)
}

pub(crate) async fn install_local(host: &Host, scopes: &BTreeSet<Scope>) -> Result<(), DeploymentError> {
    let services = manager(Machine::Local, &host.home);
    for &scope in scopes {
        let (version, digest) = local_version(&host.engine).await?;
        let upload = async |copy: &Path, privilege| Machine::Local.upload(&host.engine.path, copy, 0o755, privilege).await;
        Installation::install(&services, scope, &version, digest, upload).await?;
    }
    Ok(())
}

pub(crate) struct Release {
    pub(crate) version: String,
    digest: [u8; 32],
    asset: String,
    is_portable: bool,
}

pub(crate) async fn released(machine: &Machine, target: &Name, architecture: &Arch, engine: &Engine, checksums: &OnceCell<Vec<u8>>) -> Result<Release, DeploymentError> {
    let (local, cpu) = match architecture {
        Arch::Amd64 => ("x86_64", "x64"),
        Arch::ARM64 => ("aarch64", "arm64"),
        other => return Err(unsupported_by(target, format!("no engine release for {other}"))),
    };
    let is_portable = cfg!(all(target_os = "linux", target_env = "musl", target_feature = "crt-static")) && local == env::consts::ARCH;
    let source_build = Version::VERSION == "0.0.0" || engine.version != Version::VERSION;
    (is_portable || !source_build).ok_or_else(|| {
        let reason = format!("an engine built from source runs on another host as a static build alone, built with `--target {local}-unknown-linux-musl`");
        unsupported_by(target, reason)
    })?;
    let asset_name = format!("zirbana-linux-{cpu}");
    let release = format!("{}/releases/download/v{}", env!("CARGO_PKG_REPOSITORY"), Version::VERSION);
    let digest = if is_portable {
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
        digest.ok_or_else(|| unsupported_by(target, format!("release v{} lists no SHA-256 digest for {asset_name}", Version::VERSION)))?
    };
    Ok(Release { version: versioned(local, "linux", "musl", &digest), digest, asset: format!("{release}/{asset_name}"), is_portable })
}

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
    let services = manager(Machine::from(connection.clone()), &destination.home);
    let machine = &services.machine;
    let Release { version, digest, asset, is_portable } = released(machine, target, &destination.architecture, engine, checksums).await?;
    for &scope in scopes {
        let acquire = async |copy: &Path, privilege| {
            if is_portable {
                machine.upload(&engine.path, copy, 0o755, privilege).await
            } else {
                machine.install(&Download { url: &asset, sha256: digest }, copy, privilege).await
            }
        };
        Installation::install(&services, scope, &version, &digest, acquire).await?;
    }
    Ok(Some(version))
}

pub(crate) async fn destination(machine: &Machine, target: &Name) -> Result<Destination, DeploymentError> {
    let answered = machine.exec(shell(r#"printf '%s\n' "$HOME"; exec uname -sm"#, [""; 0]), &[], Privilege::User).await?;
    let unsupported = || unsupported_by(target, format!("needs a Linux home and a released engine architecture, got {:?}", String::from_utf8_lossy(&answered)));
    let (home, platform) = str::from_utf8(&answered).ok().and_then(|text| text.split_once('\n')).ok_or_else(unsupported)?;
    let architecture = zirbana_machine::facts::architecture(platform.trim_ascii().strip_prefix("Linux ").ok_or_else(unsupported)?);
    let home = PathBuf::from(home);
    home.is_absolute().then_some(Destination { home, architecture }).ok_or_else(unsupported)
}
