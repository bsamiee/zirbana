use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::{env, io};

use futures::future::join_all;
use hex::FromHex;
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::image::Arch;
use tokio::sync::OnceCell;
use validated::Validated;
use zirbana::daemon::Scope;
use zirbana::names::Name;
use zirbana::project::Version;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::WriteOptions;
use zirbana_service_manager::plan::Change;
use zirbana_service_manager::{Manager, Schedule, ScheduledService, ServiceError, ServiceId, ServiceManager};

use super::daemons::{manager, scope_of, service_name};
use crate::DeploymentError;
use crate::host::paths::{Directory, EngineHome, Location, path_digest};
use crate::host::{Engine, Host};

// --- [VALUES] --------------------------------------------------------------------------

const CURRENT: &str = "current";

pub(crate) const CLEANUP_INTERVAL: Duration = Duration::from_mins(15);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Destination {
    pub(crate) home: PathBuf,
    pub(crate) architecture: Arch,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Installation {
    pub version: String,
    pub differs: bool,
    pub timer: Change,
}

impl Installation {
    async fn observe(services: &ServiceManager, home: EngineHome<'_>, version: &str, expected: &[u8; 32]) -> Result<Self, ServiceError> {
        let selected = services.machine.executable_digest(&engine_path(home), scope_of(home.scope()).into()).await?;
        Ok(Self { version: version.to_owned(), differs: selected.as_ref() != Some(expected), timer: services.plan_schedule(&timer(services, home)?).await? })
    }

    async fn install(
        services: &ServiceManager,
        home: EngineHome<'_>,
        version: &str,
        expected: &[u8; 32],
        acquire: impl AsyncFnOnce(&Path, Privilege) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let (machine, privilege) = (&services.machine, Privilege::from(scope_of(home.scope())));
        let installing = async {
            services.recover(&cleanup_name(home), NonZero::<usize>::MIN).await?;
            let Self { differs, timer, .. } = Self::observe(services, home, version, expected).await?;
            if differs {
                let (copy, link) = (home.path(Location::Engine { version }), current_engine(home));
                if machine.executable_digest(&copy, privilege).await?.as_ref() != Some(expected) {
                    acquire(&copy, privilege).await?;
                }
                machine.exec(["ln", "-sfn", "--", version].map(OsStr::new).into_iter().chain([link.as_os_str()]), &[], privilege).await?;
            }
            Ok(services.apply_change(&timer).await?)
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

pub fn timer(services: &ServiceManager, home: EngineHome<'_>) -> Result<ScheduledService, ServiceError> {
    let id = ServiceId::new(cleanup_name(home), scope_of(home.scope()));
    let text = |path: &Path| path.to_str().map(str::to_owned).ok_or_else(|| ServiceError::from(io::Error::new(io::ErrorKind::InvalidFilename, path.display().to_string())));
    let units = services.schedule_paths(&id);
    let (retired, owned) = match services.manager {
        Manager::Launchd => (
            r#"rm -f "$1" "$2"; rmdir "$3" "$4"; exec launchctl remove "$0""#,
            units.into_iter().chain([services.log_path(&id), home.path(Location::Directory(Directory::Logs)), home.path(Location::Data)]).collect::<Vec<_>>(),
        ),
        Manager::Systemd => (
            r#"systemctl "$1" stop "$0.timer"; systemctl "$1" clean --what=state "$0.timer"; rm -f "$2" "$3" "$4"; exec systemctl "$1" daemon-reload"#,
            iter::chain([PathBuf::from(format!("--{}", home.scope()))], units).collect(),
        ),
    };
    let script = format!(r#"test -e "$5" || {{ {retired}; }}; shift 4; exec "$@""#);
    let selection = match home {
        EngineHome::User(folder) => vec!["--home".to_owned(), text(folder)?],
        EngineHome::System => vec!["--system".to_owned()],
    };
    let paths = owned.iter().map(PathBuf::as_path).chain([engine_path(home).as_path()]).map(text).collect::<Result<Vec<_>, _>>()?;
    let arguments = ["-c".to_owned(), script, id.name.clone()].into_iter().chain(paths).chain(["prune".to_owned()]).chain(selection).collect();
    Ok(ScheduledService { id, schedule: Schedule::Interval(CLEANUP_INTERVAL), program: "/bin/sh".to_owned(), arguments, environment: BTreeMap::new(), working_directory: None, background: true })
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
    let observed = scopes.iter().map(async |&scope| Installation::observe(&services, EngineHome::new(scope, &host.home), &version, digest).await);
    join_all(observed).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()
}

pub(crate) async fn install_local(host: &Host, scopes: &BTreeSet<Scope>) -> Result<(), DeploymentError> {
    let services = manager(Machine::Local, &host.home);
    for &scope in scopes {
        let (version, digest) = local_version(&host.engine).await?;
        let upload = async |copy: &Path, privilege| Ok(Machine::Local.upload(&host.engine.path, copy, WriteOptions { mode: 0o755, privilege, create_new: false }).await?);
        Installation::install(&services, EngineHome::new(scope, &host.home), &version, digest, upload).await?;
    }
    Ok(())
}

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
    let services = manager(Machine::from(connection.clone()), &destination.home);
    let machine = &services.machine;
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
    let installed = versioned(local, "linux", "musl", &expected);
    for &scope in scopes {
        let acquire = async |copy: &Path, privilege| {
            if portable {
                return Ok(machine.upload(&engine.path, copy, WriteOptions { mode: 0o755, privilege, create_new: false }).await?);
            }
            let (asset, checksum) = (format!("{release}/{asset_name}"), hex::encode(expected));
            let arguments = ["sh", "-c", ACQUIRE, "sh"].map(OsStr::new).into_iter().chain([copy.as_os_str(), OsStr::new(Version::VERSION), OsStr::new(&asset), OsStr::new(&checksum)]);
            Ok(machine.exec(arguments, &[], privilege).await.map(drop)?)
        };
        Installation::install(&services, EngineHome::new(scope, &destination.home), &installed, &expected, acquire).await?;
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
