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
use zirbana::names::Name;
use zirbana::project::Version;
use zirbana_filesystem::Download;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::{Period, Scope, Start};
use zirbana_service_manager::{Manager, Schedule, Service, ServiceError, ServiceId, ServiceManager, Timing};

use super::daemons::{manager, service_name};
use crate::DeploymentError;
use crate::host::paths::{Directory, EngineHome, Location, path_digest};
use crate::host::{Engine, Host};
use crate::suppliers::unsupported_by;

// --- [VALUES] --------------------------------------------------------------------------

const CURRENT: &str = "current";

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

pub(crate) struct Release {
    pub(crate) version: String,
    digest: [u8; 32],
    download: Option<String>,
}

impl Release {
    fn new(arch: &str, system: &str, abi: &str, digest: [u8; 32], download: Option<String>) -> Self {
        Self { version: format!("{}+{arch}-{system}-{abi}.{}", Version::VERSION, hex::encode(digest)), digest, download }
    }

    async fn local(engine: &Engine) -> io::Result<Self> {
        let abi = cfg_select! {
            target_env = "musl" => "musl",
            target_env = "gnu" => "gnu",
            _ => env::consts::FAMILY,
        };
        Ok(Self::new(env::consts::ARCH, env::consts::OS, abi, *engine.digest().await?, None))
    }

    pub(crate) async fn remote(machine: &Machine, target: &Name, architecture: &Arch, engine: &Engine, checksums: &OnceCell<Vec<u8>>) -> Result<Self, DeploymentError> {
        let (arch, cpu) = match architecture {
            Arch::Amd64 => ("x86_64", "x64"),
            Arch::ARM64 => ("aarch64", "arm64"),
            other => return Err(unsupported_by(target, format!("no engine release for {other}"))),
        };
        if cfg!(all(target_os = "linux", target_env = "musl", target_feature = "crt-static")) && arch == env::consts::ARCH {
            return Ok(Self::new(arch, "linux", "musl", *engine.digest().await?, None));
        }
        (Version::VERSION != "0.0.0" && engine.version == Version::VERSION)
            .ok_or_else(|| unsupported_by(target, format!("an engine built from source runs on another host as a static build alone, built with `--target {arch}-unknown-linux-musl`")))?;
        let (asset, release) = (format!("zirbana-linux-{cpu}"), format!("{}/releases/download/v{}", env!("CARGO_PKG_REPOSITORY"), Version::VERSION));
        let reading = checksums.get_or_try_init(async || {
            let url = format!("{release}/SHA256SUMS");
            machine.exec(["curl", "--fail", "--silent", "--show-error", "--location", "--", &url], &[], Privilege::User).await
        });
        let listed = str::from_utf8(reading.await?).unwrap_or_default().lines().filter_map(|line| line.strip_suffix(asset.as_str())?.strip_suffix("  "));
        let digest = listed.exactly_one().ok().and_then(|value| <[u8; 32]>::from_hex(value).ok());
        let digest = digest.ok_or_else(|| unsupported_by(target, format!("release v{} lists no SHA-256 digest for {asset}", Version::VERSION)))?;
        Ok(Self::new(arch, "linux", "musl", digest, Some(format!("{release}/{asset}"))))
    }

    async fn is_at(&self, path: &Path, machine: &Machine, privilege: Privilege) -> Result<bool, MachineError> { Ok(machine.digests([path], true, privilege).await?.get(path) == Some(&self.digest)) }

    async fn observe(&self, services: &ServiceManager, scope: Scope) -> Result<Installation, NEVec<ServiceError>> {
        let home = EngineHome::new(scope, &services.home);
        let (name, timer) = (cleanup_name(home), [timer(services, home)?]);
        let differs = !self.is_at(&engine_path(home), &services.machine, scope.into()).await.map_err(ServiceError::from)?;
        Ok(Installation { version: self.version.clone(), scope, differs, timer: services.plan(&name, &timer, &services.observe(&name, &timer).await?)? })
    }

    async fn install(&self, services: &ServiceManager, engine: &Engine, scopes: &BTreeSet<Scope>) -> Result<(), DeploymentError> {
        let machine = &services.machine;
        for &scope in scopes {
            let (home, privilege) = (EngineHome::new(scope, &services.home), Privilege::from(scope));
            let installing = async {
                services.recover(&cleanup_name(home), NonZero::<usize>::MIN).await?;
                let Installation { differs, timer, .. } = self.observe(services, scope).await?;
                if differs {
                    let copy = home.path(Location::Engine { version: &self.version });
                    match &self.download {
                        _ if self.is_at(&copy, machine, privilege).await? => (),
                        Some(url) => machine.install(&Download { url, sha256: self.digest }, &copy, privilege).await?,
                        None => machine.upload(&engine.path, &copy, 0o755, privilege).await?,
                    }
                    machine.link(self.version.as_ref(), &current_engine(home), privilege).await?;
                }
                Ok(services.apply(&timer, NonZero::<usize>::MIN).await?)
            };
            machine.while_locked(&home.path(Location::InstallLock), privilege, installing, DeploymentError::from).await?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn engine_path(home: EngineHome<'_>) -> PathBuf { home.path(Location::Engine { version: CURRENT }) }

pub(crate) fn current_engine(home: EngineHome<'_>) -> PathBuf { home.path(Location::Directory(Directory::Engine)).join(CURRENT) }

pub(crate) fn cleanup_name(home: EngineHome<'_>) -> String { service_name(&format!("prune.{}", path_digest(&home.path(Location::Data)))) }

pub fn timer(services: &ServiceManager, home: EngineHome<'_>) -> Result<Service, ServiceError> {
    const INTERVAL: Period = Period::from_mins(15).unwrap();
    let id = ServiceId::new(cleanup_name(home), home.scope());
    let text = |path: &Path| path.to_str().map(str::to_owned).ok_or_else(|| ServiceError::from(io::Error::new(io::ErrorKind::InvalidFilename, path.display().to_string())));
    let unit = services.unit_path(&id, Start::Login);
    let (script, owned) = match services.manager {
        Manager::Launchd => (r#"test -e "$5" || { rm -f "$1" "$2"; rmdir "$3" "$4"; exec launchctl remove "$0"; }; shift 4; exec "$@""#, vec![
            unit,
            services.log_path(&id),
            home.path(Location::Directory(Directory::Logs)),
            home.path(Location::Data),
        ]),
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
    Ok(Service { id, program: "/bin/sh".to_owned(), arguments, schedule: Some(Schedule { timing: Timing::Interval(INTERVAL), within: INTERVAL.into() }), background: true, .. })
}

pub(crate) async fn installations(host: &Host, scopes: &BTreeSet<Scope>) -> Result<Vec<Installation>, NEVec<ServiceError>> {
    if scopes.is_empty() {
        return Ok(Vec::new());
    }
    let (services, release) = (manager(Machine::Local, &host.home), Release::local(&host.engine).await.map_err(ServiceError::from)?);
    let observed = scopes.iter().map(async |&scope| release.observe(&services, scope).await);
    let (planned, failed): (Vec<_>, Vec<_>) = join_all(observed).await.into_iter().partition_result();
    NEVec::try_from_vec(failed.into_iter().flatten().collect()).map_or(Ok(planned), Err)
}

pub(crate) async fn install_local(host: &Host, scopes: &BTreeSet<Scope>) -> Result<(), DeploymentError> {
    Release::local(&host.engine).await?.install(&manager(Machine::Local, &host.home), &host.engine, scopes).await
}

pub(crate) async fn install_remote(
    connection: &zirbana_ssh::Client,
    target: &Name,
    Destination { home, architecture }: &Destination,
    engine: &Engine,
    checksums: &OnceCell<Vec<u8>>,
    scopes: &BTreeSet<Scope>,
) -> Result<String, DeploymentError> {
    let services = manager(Machine::from(connection.clone()), home);
    let release = Release::remote(&services.machine, target, architecture, engine, checksums).await?;
    release.install(&services, engine, scopes).await?;
    Ok(release.version)
}

pub(crate) async fn destination(machine: &Machine, target: &Name) -> Result<Destination, DeploymentError> {
    let answered = machine.exec(shell(r#"printf '%s\n' "$HOME"; exec uname -sm"#, [""; 0]), &[], Privilege::User).await?;
    let unsupported = || unsupported_by(target, format!("needs a Linux home and a released engine architecture, got {:?}", String::from_utf8_lossy(&answered)));
    let (home, platform) = str::from_utf8(&answered).ok().and_then(|text| text.split_once('\n')).ok_or_else(unsupported)?;
    let architecture = zirbana_machine::facts::architecture(platform.trim_ascii().strip_prefix("Linux ").ok_or_else(unsupported)?);
    let home = PathBuf::from(home);
    home.is_absolute().then_some(Destination { home, architecture }).ok_or_else(unsupported)
}
