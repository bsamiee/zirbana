use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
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
use crate::host::paths::{Directory, EngineHome, Location, path_digest};
use crate::host::{Engine, Host};
use crate::suppliers::unsupported_by;
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const CURRENT: &str = "current";
pub(crate) const CHECKSUMS: &str = "SHA256SUMS";
const ENGINE_ASSETS: &str = "ZIRBANA_ENGINE_ASSETS";
const LINUX: [(Arch, &str, &str); 2] = [(Arch::Amd64, "x86_64", "zirbana-linux-x64"), (Arch::ARM64, "aarch64", "zirbana-linux-arm64")];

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
    source: Source,
}

enum Source {
    File(PathBuf),
    Download(String),
}

impl Release {
    fn new(arch: &str, system: &str, abi: &str, digest: [u8; 32], source: Source) -> Self {
        let version = Version::VERSION;
        let separator = if version.contains('+') { '.' } else { '+' };
        Self { version: format!("{version}{separator}{arch}-{system}-{abi}.{}", hex::encode(digest)), digest, source }
    }

    async fn local(engine: &Engine) -> io::Result<Self> {
        let abi = cfg_select! {
            target_env = "musl" => "musl",
            target_env = "gnu" => "gnu",
            _ => env::consts::FAMILY,
        };
        Ok(Self::new(env::consts::ARCH, env::consts::OS, abi, engine.digest().await?, Source::File(engine.path.clone())))
    }

    pub(crate) async fn bundle(machine: &Machine, target: &Name, engine: &Engine, required: impl Fn(&str) -> bool) -> Result<BTreeMap<String, Self>, DeploymentError> {
        let checksums = OnceCell::new();
        let mut releases = BTreeMap::new();
        for (architecture, _, asset) in LINUX {
            let staged = env::var_os(ENGINE_ASSETS).map_or_else(|| engine.path.with_file_name(asset), |directory| PathBuf::from(directory).join(asset));
            if required(asset) || fs_err::tokio::try_exists(&staged).await? {
                releases.insert(asset.to_owned(), Self::remote(machine, target, &architecture, engine, &checksums).await?);
            }
        }
        Ok(releases)
    }

    pub(crate) async fn remote(machine: &Machine, target: &Name, architecture: &Arch, engine: &Engine, checksums: &OnceCell<Vec<u8>>) -> Result<Self, DeploymentError> {
        let (arch, asset) = linux(target, architecture)?;
        let adjacent = engine.path.with_file_name(asset);
        let version = Version::VERSION;
        let staged = match env::var_os(ENGINE_ASSETS) {
            Some(directory) => Some(PathBuf::from(directory).join(asset)),
            None if cfg!(all(target_os = "linux", target_env = "musl", target_feature = "crt-static")) && arch == env::consts::ARCH => return Self::local(engine).await.map_err(DeploymentError::from),
            None if fs_err::tokio::try_exists(&adjacent).await? => Some(adjacent),
            None => None,
        };
        if let Some(path) = staged {
            let (sums, file) = tokio::join!(fs_err::tokio::read(path.with_file_name(CHECKSUMS)), fs_err::tokio::metadata(&path));
            file?;
            return Ok(Self::new(arch, "linux", "musl", asset_digest(&sums?, asset, target)?, Source::File(path)));
        }
        (version != "0.0.0").ok_or_else(|| unsupported_by(target, format!("stage {asset} and {CHECKSUMS} in {ENGINE_ASSETS}, or use a static build for {arch}-unknown-linux-musl")))?;
        let release = format!("{}/releases/download/v{version}", env!("CARGO_PKG_REPOSITORY"));
        let reading = checksums.get_or_try_init(async || {
            let url = format!("{release}/{CHECKSUMS}");
            machine.exec(["curl", "--fail", "--silent", "--show-error", "--location", "--", &url], &[], Privilege::User).await
        });
        Ok(Self::new(arch, "linux", "musl", asset_digest(reading.await?, asset, target)?, Source::Download(format!("{release}/{asset}"))))
    }

    async fn is_at(&self, path: &Path, machine: &Machine, privilege: Privilege) -> Result<bool, MachineError> { Ok(machine.digests([path], true, privilege).await?.get(path) == Some(&self.digest)) }

    pub(crate) const fn checksum(&self) -> [u8; 32] { self.digest }

    pub(crate) async fn read(&self) -> Result<Vec<u8>, DeploymentError> {
        let path = match &self.source {
            Source::Download(url) => return Download { url, sha256: self.digest }.read().await.map_err(|error| DeploymentError::foreign(FailureClass::Unavailable, error)),
            Source::File(path) => path,
        };
        let (path, digest) = (path.clone(), self.digest);
        tokio::task::spawn_blocking(move || {
            let contents = fs_err::read(&path)?;
            (zirbana_filesystem::digest(contents.as_slice())? == digest)
                .then_some(contents)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("`{}` changed after its checksum was read", path.display())).into())
        })
        .await
        .map_err(io::Error::from)?
    }

    pub(crate) async fn place(&self, machine: &Machine, path: &Path, privilege: Privilege) -> Result<(), MachineError> {
        match &self.source {
            _ if self.is_at(path, machine, privilege).await? => Ok(()),
            Source::Download(url) => machine.install(&Download { url, sha256: self.digest }, path, privilege).await,
            Source::File(source) => {
                machine.upload(source, path, 0o755, privilege).await?;
                let received = self.is_at(path, machine, privilege).await?;
                Ok(received.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("`{}` differs from its recorded SHA-256", source.display())))?)
            }
        }
    }

    async fn observe(&self, services: &ServiceManager, scope: Scope) -> Result<Installation, NEVec<ServiceError>> {
        let home = EngineHome::new(scope, &services.home);
        let (name, timer) = (cleanup_name(home), [timer(services, home)?]);
        let differs = !self.is_at(&engine_path(home), &services.machine, scope.into()).await.map_err(ServiceError::from)?;
        Ok(Installation { version: self.version.clone(), scope, differs, timer: services.plan(&name, &timer, &services.observe(&name, &timer).await?)? })
    }

    async fn install(&self, services: &ServiceManager, scopes: &BTreeSet<Scope>) -> Result<(), DeploymentError> {
        let machine = &services.machine;
        for &scope in scopes {
            let (home, privilege) = (EngineHome::new(scope, &services.home), Privilege::from(scope));
            let installing = async {
                services.recover(&cleanup_name(home), NonZero::<usize>::MIN).await?;
                let Installation { differs, timer, .. } = self.observe(services, scope).await?;
                if differs {
                    let copy = home.path(Location::Engine { version: &self.version });
                    self.place(machine, &copy, privilege).await?;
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

fn asset_digest(checksums: &[u8], asset: &str, target: &Name) -> Result<[u8; 32], DeploymentError> {
    let listed = str::from_utf8(checksums).unwrap_or_default().lines().filter_map(|line| line.strip_suffix(asset)?.strip_suffix("  "));
    listed.exactly_one().ok().and_then(|value| <[u8; 32]>::from_hex(value).ok()).ok_or_else(|| unsupported_by(target, format!("{CHECKSUMS} lists no SHA-256 digest for {asset}")))
}

pub(crate) fn linux(target: &Name, architecture: &Arch) -> Result<(&'static str, &'static str), DeploymentError> {
    LINUX.into_iter().find(|(supported, ..)| supported == architecture).map(|(_, arch, asset)| (arch, asset)).ok_or_else(|| unsupported_by(target, format!("no engine release for {architecture}")))
}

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
    Release::local(&host.engine).await?.install(&manager(Machine::Local, &host.home), scopes).await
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
    release.install(&services, scopes).await?;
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
