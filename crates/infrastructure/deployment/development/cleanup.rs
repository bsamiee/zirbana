use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::fs::Metadata;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use futures::future;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use semver::Version;
use serde::Serialize;
use tokio::task;
use tokio_util::sync::CancellationToken;
use zirbana_docker::expiry::Sweep;
use zirbana_docker::projects::removal::Scope;
use zirbana_docker::Docker;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_filesystem::{Cache, existing};
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Logs;
use zirbana_service_manager::{InstalledService, ServiceError, ServiceManager};

use crate::development::{checkouts, guest, sessions};
use crate::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX, SESSION_NAME};
use crate::host::processors;
use crate::machines::bootstrap::{cleanup_name, current_engine, engine_path};
use crate::machines::daemons::{manager, scope_of};
use crate::ownership::{NAMESPACE, home_identity};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct EngineFiles {
    pub engines: BTreeMap<String, PathBuf>,
    pub current: Option<PathBuf>,
    pub services: Vec<InstalledService>,
}

#[derive(Debug, Default, Serialize)]
pub struct Removed {
    pub engines: BTreeSet<String>,
    pub checkouts: Vec<PathBuf>,
    pub readings: usize,
    #[serde(skip)]
    pub failures: Vec<DeploymentError>,
}

impl fmt::Display for Removed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.engines.iter().try_for_each(|version| writeln!(out, "engine {version}"))?;
        self.checkouts.iter().try_for_each(|folder| writeln!(out, "checkout {}", folder.display()))?;
        (self.readings > 0).then(|| writeln!(out, "{} build readings", self.readings)).transpose().map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COLLECTION]

pub(crate) async fn collect_if_due(folder: &Path) {
    let home = EngineHome::User(folder);
    let timer = manager(Machine::Local, folder).status(zirbana_service_manager::supervision::Scope::User, &cleanup_name(home)).await.unwrap_or_else(|failure| {
        tracing::warn!(error = %Report::new(failure), "could not observe the cleanup timer");
        None
    });
    if !timer.is_some_and(|timer| timer.is_active() && timer.enabled != Some(false)) {
        let collected = Box::pin(collect(home, &CancellationToken::new())).await.and_then(|removed| DeploymentError::all(removed.failures));
        collected.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "cleanup could not finish"));
    }
}

pub async fn collect(home: EngineHome<'_>, stop: &CancellationToken) -> Result<Removed, DeploymentError> {
    let bound = processors();
    let lock = home.path(Location::MaintenanceLock);
    let Some(_holding) = vacant(lock.clone()).await? else {
        tracing::info!(lock = %lock.display(), "cleanup is running");
        return Ok(Removed::default());
    };
    let now = Timestamp::now();
    let installation = home.path(Location::InstallLock);
    let pruning = async {
        let engines = plan(home, &observe(home).await?);
        let services = services(home);
        let ((engines, failed), rotated) = tokio::join!(prune(home, engines), services.rotate_logs(RESOURCE_PREFIX, scope_of(home.scope())));
        Ok((engines, failed.into_iter().chain(rotated.err().into_iter().flatten()).collect::<Vec<_>>()))
    };
    let services = Machine::Local.while_locked(&installation, scope_of(home.scope()).into(), pruning, |failed| NEVec::new(ServiceError::from(failed)));
    let caches = Cache::prune(home.path(Location::Directory(Directory::Readings)));
    let reaching = async {
        let (selected, unreachable) = match guest::connect(home).await {
            Ok(docker) => (Some(docker), None),
            Err(failure) if failure.is_stopped() => (None, None),
            Err(failure) => (None, Some(DeploymentError::from(failure))),
        };
        let (engines, unread) = match home {
            EngineHome::User(folder) => checkouts::engines(folder, selected).await.map_or_else(|failure| (BTreeMap::new(), Some(failure)), |engines| (engines, None)),
            EngineHome::System => (selected.into_iter().map(|docker| (String::new(), docker)).collect(), None),
        };
        let dockers = engines.values().cloned().collect::<Vec<_>>();
        let (expired, sessions) = tokio::join!(expire(&dockers, home, now, bound), collect_sessions(&dockers, home, bound));
        let failures = unreachable.into_iter().chain(unread).chain(expired.err()).chain(sessions.err()).collect::<Vec<_>>();
        (engines, failures)
    };
    let objects = async {
        let (engines, unfinished) = stop.run_until_cancelled(Box::pin(reaching)).await.unwrap_or_default();
        let abandoned = match home {
            EngineHome::User(folder) => checkouts::collect(&engines, folder, bound, stop).await.unwrap_or_else(|failure| (Vec::new(), vec![failure])),
            EngineHome::System => (Vec::new(), Vec::new()),
        };
        (abandoned, unfinished)
    };
    let (services, caches, ((checkouts, kept), unfinished)) = tokio::join!(stop.run_until_cancelled(services), stop.run_until_cancelled(caches), Box::pin(objects));
    let (engines, failed) = services.map_or_default(|pruned| pruned.unwrap_or_else(|failures| (BTreeSet::new(), failures.into_iter().collect())));
    let (readings, unread) = caches.map_or_default(|pruned| pruned.map_or_else(|failure| (0, Some(failure.into())), |readings| (readings, None)));
    Ok(Removed { engines, checkouts, readings, failures: failed.into_iter().map(DeploymentError::from).chain(unread).chain(unfinished).chain(kept).collect() })
}

pub(super) async fn vacant(lock: PathBuf) -> io::Result<Option<Lock>> { task::spawn_blocking(move || Lock::try_acquire(&lock, Access::Exclusive)).await? }

async fn expire(engines: &[Docker], home: EngineHome<'_>, now: Timestamp, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let (identity, deadlines) = (home_identity(home)?, home.path(Location::Directory(Directory::Deadlines)));
    Ok(Sweep { engines, namespace: &NAMESPACE, home: &identity, deadlines: &deadlines, now, bound }.remove_expired().await?)
}

pub(super) async fn collect_sessions(engines: &[Docker], home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let identity = home_identity(home)?;
    let listing = join_all(engines.iter().map(async |docker| Ok::<_, DeploymentError>((docker, docker.engines(const { &NAMESPACE }, &identity).await?))));
    let (sockets, listed) = future::join(entries(home.path(Location::Directory(Directory::Session))), listing).await;
    let sockets = sockets?;
    let sockets = sockets.iter().filter(|(_, metadata)| metadata.file_type().is_socket()).filter_map(|(path, _)| path.file_name()?.to_str()?.strip_suffix(".sock"));
    let (held, unread): (Vec<_>, Vec<_>) = listed.into_iter().partition_result();
    let versions = held.iter().flat_map(|(_, versions)| versions).map(String::as_str).chain(sockets).filter(|version| Version::parse(version).is_ok()).unique();
    let ending = versions.map(async |version| match sessions::endpoint(home, version).try_reclaim() {
        Ok(Some(_locks)) => {
            let scope = Scope { namespace: &NAMESPACE, home: &identity, engine: version, session: None };
            let emptied = join_all(held.iter().filter(|(_, versions)| versions.contains(version)).map(|(docker, _)| docker.remove_scope(scope, bound))).await;
            DeploymentError::all(emptied.into_iter().filter_map(Result::err).map(DeploymentError::from))
        }
        Ok(None) => Ok(()),
        Err(source) => Err(DeploymentError::foreign(FailureClass::Unavailable, source)),
    });
    let ended = join_all(ending).await;
    DeploymentError::all(unread.into_iter().chain(ended.into_iter().filter_map(Result::err)))
}

// --- [ENGINE_FILES]

fn services(home: EngineHome<'_>) -> ServiceManager {
    match home {
        EngineHome::User(folder) => manager(Machine::Local, folder),
        EngineHome::System => manager(Machine::Local, Path::new("/")),
    }
}

pub(super) async fn entries(folder: PathBuf) -> Result<Vec<(PathBuf, Metadata)>, ServiceError> {
    let listed = task::spawn_blocking(move || {
        let listing = existing(fs_err::read_dir(&folder))?.into_iter().flatten();
        listing.filter_map(|read| existing(read.and_then(|entry| entry.metadata().map(|metadata| (entry.path(), metadata)))).transpose()).collect::<io::Result<Vec<_>>>()
    });
    Ok(listed.await.map_err(io::Error::from)??)
}

async fn observe(home: EngineHome<'_>) -> Result<EngineFiles, NEVec<ServiceError>> {
    let supervised = services(home);
    let (engines, installed) = future::join(entries(home.path(Location::Directory(Directory::Engine))), supervised.installed(RESOURCE_PREFIX, scope_of(home.scope()))).await;
    let engines = engines?.into_iter().filter(|(path, metadata)| metadata.is_dir() && path.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
    let engines = engines.filter_map(|(path, _)| path.file_name()?.to_str().map(|version| (version.to_owned(), home.path(Location::Engine { version })))).collect::<BTreeMap<_, _>>();
    let current = fs_err::read_link(current_engine(home)).ok().and_then(|version| engines.get(version.to_str()?).cloned());
    Ok(EngineFiles { engines, current, services: installed? })
}

#[must_use]
pub fn plan(home: EngineHome<'_>, EngineFiles { engines, current, services }: &EngineFiles) -> BTreeSet<String> {
    let complete = services.iter().all(|service| service.command.is_some());
    let words = services.iter().filter_map(|service| service.command.as_ref()).flatten().map(Path::new).collect::<BTreeSet<_>>();
    let uses_current = words.contains(engine_path(home).as_path());
    let selected = current.as_deref().filter(|_| uses_current);
    let known_engines = complete && (!uses_current || selected.is_some());
    engines.iter().filter(|(_, engine)| known_engines && !words.contains(engine.as_path()) && selected != Some(engine.as_path())).map(|(version, _)| version.clone()).collect()
}

async fn prune(home: EngineHome<'_>, engines: BTreeSet<String>) -> (BTreeSet<String>, Vec<ServiceError>) {
    let (folder, session) = (home.path(Location::Directory(Directory::Engine)), home.path(Location::Log { name: SESSION_NAME }));
    let pruned = task::spawn_blocking(move || {
        let (removed, failed): (BTreeSet<_>, Vec<_>) = engines.into_iter().map(|version| existing(fs_err::remove_dir_all(folder.join(&version))).map(|_| version)).partition_result();
        (removed, failed.into_iter().chain(Logs::default().rotate(&session).err()).map(ServiceError::from).collect())
    });
    pruned.await.unwrap_or_else(|failure| (BTreeSet::new(), vec![io::Error::from(failure).into()]))
}
