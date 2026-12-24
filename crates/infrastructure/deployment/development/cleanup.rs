use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::fs::Metadata;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};

use futures::future;
use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use semver::Version;
use serde::{Deserialize, Serialize};
use tokio::task;
use validated::Validated;
use zirbana::container::Logs;
use zirbana::daemon::Daemon;
use zirbana::errors::grouped;
use zirbana::quantities::Size;
use zirbana_build::WorkingTree;
use zirbana_docker::Docker;
use zirbana_docker::expiry::Sweep;
use zirbana_docker::projects::removal::Scope;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_machine::Machine;
use zirbana_machine::files::WriteOptions;
use zirbana_registry::AuthConfig;
use zirbana_service_manager::{InstalledService, Manager, ServiceError};

use crate::DeploymentError;
use crate::application::image::evaluator;
use crate::development::{checkouts, guest, sessions};
use crate::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX, SESSION_NAME};
use crate::host::processors;
use crate::machines::bootstrap::{CLEANUP_INTERVAL, cleanup_name, current_engine, engine_path};
use crate::machines::daemons::{manager, scope_of};
use crate::ownership::{NAMESPACE, WorkloadLabel, home_identity};

// --- [VALUES] --------------------------------------------------------------------------

const RETENTION: SignedDuration = SignedDuration::from_hours(30 * 24);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct EngineFiles {
    pub engines: BTreeMap<String, PathBuf>,
    pub current: Option<PathBuf>,
    pub services: Vec<InstalledService>,
    pub logs: BTreeMap<String, u64>,
    pub log_limits: LogLimits,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(transparent)]
pub struct LogLimits(pub BTreeMap<String, Logs>);

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Prunable {
    pub engines: BTreeSet<String>,
    pub rotated: BTreeMap<String, BTreeSet<NonZero<u32>>>,
    pub removed: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COLLECTION]

pub(crate) async fn collect_if_due(folder: &Path) {
    let home = EngineHome::User(folder);
    let timer = manager(Machine::Local, folder).schedule_status(zirbana_service_manager::Scope::User, &cleanup_name(home)).await.unwrap_or_else(|failure| {
        tracing::warn!(error = %Report::new(failure), "could not observe the cleanup timer");
        None
    });
    if !timer.is_some_and(|timer| timer.is_armed()) {
        collect(home).await.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "cleanup could not finish"));
    }
}

pub async fn collect(home: EngineHome<'_>) -> Result<(), DeploymentError> {
    let bound = processors()?;
    let path = home.path(Location::MaintenanceLock);
    let holding = task::spawn_blocking(move || {
        Lock::try_acquire(&path, Access::Exclusive).inspect(|held| {
            if held.is_none() {
                tracing::info!(lock = %path.display(), "cleanup is running");
            }
        })
    });
    let Some(_holding) = holding.await.map_err(io::Error::from)?? else { return Ok(()) };
    let now = Timestamp::now();
    let installation = home.path(Location::InstallLock);
    let pruning = async {
        let prunable = plan(home, &observe(home).await?);
        let Prunable { engines, rotated, removed } = &prunable;
        tracing::info!(engines = engines.len(), rotated = rotated.len(), removed = removed.len(), "removing engine files");
        prune(home, prunable).await
    };
    let services = Machine::Local.while_locked(&installation, scope_of(home.scope()).into(), pruning, |failed| NEVec::new(ServiceError::from(failed)));
    let caches = async {
        let snapshots = async { WorkingTree::prune(home.path(Location::Directory(Directory::Snapshots)), now - CLEANUP_INTERVAL).await };
        let (snapshots, readings) = tokio::join!(snapshots, async { evaluator(home, AuthConfig::default()).prune(now - RETENTION).await });
        let (snapshots, unread) = snapshots.unwrap_or_else(|failure| (0, vec![failure.into()]));
        tracing::info!(snapshots, readings = readings.as_ref().copied().unwrap_or_default(), "removed expired build inputs");
        DeploymentError::all(unread.into_iter().map(DeploymentError::from).chain(readings.err().map(DeploymentError::from)))
    };
    let objects = async {
        let (docker, unreachable) = match guest::connect(home).await {
            Ok(docker) => (docker, None),
            Err(failure) => (None, Some(failure.into())),
        };
        let expired = OptionFuture::from(docker.as_ref().map(|docker| expire(docker, home, now, bound)));
        let (expired, sessions) = tokio::join!(expired, collect_sessions(docker.as_ref(), home, bound));
        let abandoned = match home {
            EngineHome::User(folder) => checkouts::collect(docker.as_ref(), folder, bound).await,
            EngineHome::System => Ok(()),
        };
        DeploymentError::all(unreachable.into_iter().chain([expired.unwrap_or(Ok(())), sessions, abandoned].into_iter().filter_map(Result::err)))
    };
    let (services, caches, objects) = tokio::join!(services, caches, Box::pin(objects));
    DeploymentError::all([services.map_err(DeploymentError::from), caches, objects].into_iter().filter_map(Result::err))
}

async fn expire(docker: &Docker, home: EngineHome<'_>, now: Timestamp, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let (identity, deadlines) = (home_identity(home)?, home.path(Location::Directory(Directory::Deadlines)));
    let expired = docker.remove_expired(Sweep { namespace: &NAMESPACE, home: &identity, deadlines: &deadlines, now, helpers_before: now - CLEANUP_INTERVAL, bound }).await;
    let images = docker.prune_images(&NAMESPACE.key(WorkloadLabel::Build), &[], now - RETENTION, bound).await;
    DeploymentError::all(expired.err().into_iter().chain(images.err()).map(DeploymentError::from))
}

async fn collect_sessions(docker: Option<&Docker>, home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let identity = home_identity(home)?;
    let labels = OptionFuture::from(docker.map(|docker| docker.engines(const { &NAMESPACE }, &identity)));
    let (sockets, labels) = future::join(entries(home.path(Location::Directory(Directory::Session))), labels).await;
    let sockets = sockets?;
    let sockets = sockets.iter().filter(|(_, metadata)| metadata.file_type().is_socket()).filter_map(|(path, _)| path.file_name()?.to_str()?.strip_suffix(".sock"));
    let (engines, unread) = match labels.unwrap_or_else(|| Ok(BTreeSet::new())) {
        Ok(engines) => (engines, None),
        Err(failures) => (BTreeSet::new(), Some(DeploymentError::from(failures))),
    };
    let mut failures = Vec::from_iter(unread);
    for engine in engines.iter().map(String::as_str).chain(sockets).filter(|version| Version::parse(version).is_ok()).unique() {
        match sessions::endpoint(home, engine).try_reclaim() {
            Ok(Some(_locks)) if let Some(docker) = docker.filter(|_| engines.contains(engine)) => {
                let removed = docker.remove_scope(Scope { namespace: &NAMESPACE, home: &identity, engine, session: None, project: None }, bound).await;
                failures.extend(removed.err().map(DeploymentError::from));
            }
            Ok(_) => (),
            Err(source) => failures.push(io::Error::other(source).into()),
        }
    }
    DeploymentError::all(failures)
}

// --- [ENGINE_FILES]

fn limits_file(home: EngineHome<'_>) -> PathBuf { home.path(Location::Directory(Directory::Logs)).join("limits.json") }

pub(crate) async fn record_log_limits<K, O>(folder: &Path, daemons: &[Daemon<K, zirbana::daemon::Scope, O>], prefix: &str) -> Result<(), DeploymentError> {
    if Manager::LOCAL == Manager::Systemd {
        return Ok(());
    }
    for (scope, stated) in grouped::<_, _, BTreeMap<_, _>>(daemons.iter().map(|daemon| (daemon.scope, [(format!("{prefix}{}", daemon.id.name()), daemon.logs.unwrap_or_default())]))) {
        let (home, privilege) = (EngineHome::new(scope, folder), scope_of(scope).into());
        let file = limits_file(home);
        let recording = async {
            let held = Machine::Local.read(&file, privilege).await?.map(|bytes| zirbana::decoding::read::<LogLimits>(&bytes)).transpose()?.unwrap_or_default();
            let limits = LogLimits(held.0.iter().filter(|(name, _)| !name.starts_with(prefix)).map(|(name, limits)| (name.clone(), *limits)).chain(stated).collect());
            if limits.0 != held.0 {
                Machine::Local.write(&file, serde_json::to_vec(&limits)?, WriteOptions { mode: 0o644, privilege, create_new: false }).await?;
            }
            Ok(())
        };
        Machine::Local.while_locked(&home.path(Location::InstallLock), privilege, recording, DeploymentError::from).await?;
    }
    Ok(())
}

pub(super) async fn entries(folder: PathBuf) -> Result<Vec<(PathBuf, Metadata)>, ServiceError> {
    let listed = task::spawn_blocking(move || match fs_err::read_dir(&folder) {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        listing => listing?
            .filter_map(|read| match read.and_then(|entry| entry.metadata().map(|metadata| (entry.path(), metadata))) {
                Err(absent) if absent.kind() == io::ErrorKind::NotFound => None,
                outcome => Some(outcome),
            })
            .collect::<io::Result<Vec<_>>>(),
    });
    Ok(listed.await.map_err(io::Error::from)??)
}

pub async fn observe(home: EngineHome<'_>) -> Result<EngineFiles, NEVec<ServiceError>> {
    let [engine, logs] = [Directory::Engine, Directory::Logs].map(|directory| home.path(Location::Directory(directory)));
    let user = match home {
        EngineHome::User(folder) => folder,
        EngineHome::System => Path::new("/"),
    };
    let services = manager(Machine::Local, user);
    let (engines, logged, installed) = future::join3(entries(engine), entries(logs), services.installed(RESOURCE_PREFIX, scope_of(home.scope()))).await;
    let installed = match installed {
        Ok(installed) => Validated::Good(installed),
        Err(failures) => Validated::Fail(failures),
    };
    let log_limits = match fs_err::read(limits_file(home)) {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(LogLimits::default()),
        read => read.map_err(ServiceError::from).and_then(|bytes| Machine::Local.decode("log limits", &bytes).map_err(ServiceError::from)),
    };
    Validated::from(engines)
        .map4(Validated::from(logged), installed, Validated::from(log_limits), |engines, logged, installed, log_limits| {
            let engines = engines.into_iter().filter(|(path, metadata)| metadata.is_dir() && path.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
            let logged = logged.into_iter().filter(|(_, metadata)| metadata.is_file());
            let engines = engines.filter_map(|(path, _)| path.file_name()?.to_str().map(|version| (version.to_owned(), home.path(Location::Engine { version })))).collect::<BTreeMap<_, _>>();
            let current = fs_err::read_link(current_engine(home)).ok().and_then(|version| engines.get(version.to_str()?).cloned());
            EngineFiles { engines, current, services: installed, logs: logged.filter_map(|(path, metadata)| Some((path.file_name()?.to_str()?.to_owned(), metadata.len()))).collect(), log_limits }
        })
        .ok()
}

#[must_use]
pub fn plan(home: EngineHome<'_>, EngineFiles { engines, current, services, logs, log_limits }: &EngineFiles) -> Prunable {
    let complete = services.iter().all(|service| service.command.is_some());
    let words = services.iter().filter_map(|service| service.command.as_ref()).flatten().map(Path::new).collect::<BTreeSet<_>>();
    let uses_current = words.contains(engine_path(home).as_path());
    let selected = current.as_deref().filter(|_| uses_current);
    let known_engines = complete && (!uses_current || selected.is_some());
    let limits =
        services.iter().map(|service| service.service.name.as_str()).map(|name| (name, log_limits.0.get(name).copied())).chain([(SESSION_NAME, Some(Logs::default()))]).collect::<BTreeMap<_, _>>();
    let generations = logs.iter().filter_map(|(file, &length)| {
        let (name, suffix) = file.rsplit_once(".log").filter(|(name, _)| name.starts_with(RESOURCE_PREFIX) || *name == SESSION_NAME)?;
        let number = match suffix.strip_prefix('.') {
            Some(digits) => digits.parse::<NonZero<u32>>().ok().filter(|number| number.to_string() == digits).map(NonZero::get),
            None => suffix.is_empty().then_some(0),
        };
        Some((name, [(number?, (file, length))]))
    });
    let managed = grouped::<_, _, BTreeMap<u32, (&String, u64)>>(generations).into_iter().filter_map(|(name, files)| match limits.get(name) {
        Some(Some(Logs { max_size: Size(bytes), max_files })) => Some((name, files, bytes.get(), max_files.get())),
        None if complete => Some((name, files, u64::MAX, 0)),
        Some(None) | None => None,
    });
    let managed = managed.collect::<Vec<_>>();
    let rotated = managed.iter().filter(|(_, files, limit, _)| files.get(&0).is_some_and(|(_, length)| length > limit)).map(|(name, files, _, count)| {
        let next = files.keys().filter_map(|number| number.checked_add(1)).filter(|number| number < count).filter_map(NonZero::new);
        ((*name).to_owned(), next.collect())
    });
    Prunable {
        engines: engines.iter().filter(|(_, engine)| known_engines && !words.contains(engine.as_path()) && selected != Some(engine.as_path())).map(|(version, _)| version.clone()).collect(),
        rotated: rotated.collect(),
        removed: managed.iter().flat_map(|(_, files, _, count)| files.range(count..).map(|(_, (file, _))| (*file).clone())).collect(),
    }
}

pub async fn prune(home: EngineHome<'_>, Prunable { engines, rotated, removed }: Prunable) -> Result<(), NEVec<ServiceError>> {
    let [engine, logs] = [Directory::Engine, Directory::Logs].map(|directory| home.path(Location::Directory(directory)));
    let rotated = rotated.into_iter().map(|(name, generations)| (home.path(Location::Log { name: &name }), generations)).collect::<Vec<_>>();
    let pruned = task::spawn_blocking(move || {
        let engines = engines.into_iter().map(|version| ignore_missing(fs_err::remove_dir_all(engine.join(version))));
        let removed = removed.into_iter().map(|file| ignore_missing(fs_err::remove_file(logs.join(file))));
        let rotated = rotated.into_iter().map(|(log, generations)| ignore_missing(rotate(&log, generations)));
        engines.chain(removed).chain(rotated).map(|step| step.map_err(ServiceError::from)).collect::<Validated<(), _>>()
    });
    pruned.await.map_err(io::Error::from).map_err(ServiceError::from)?.ok()
}

fn rotate(log: &Path, generations: BTreeSet<NonZero<u32>>) -> io::Result<()> {
    let mut live = fs_err::OpenOptions::new().read(generations.contains(&NonZero::<u32>::MIN)).write(true).open(log)?;
    let archive = |number: u32| log.with_added_extension(number.to_string());
    generations.into_iter().rev().map(NonZero::get).try_for_each(|number| match number {
        1 => zirbana_filesystem::replace(&archive(1), live.metadata()?.permissions().mode() & 0o777, &mut live),
        number => ignore_missing(fs_err::rename(archive(number - 1), archive(number))),
    })?;
    live.set_len(0)
}

fn ignore_missing(removal: io::Result<()>) -> io::Result<()> {
    match removal {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removal => removal,
    }
}
