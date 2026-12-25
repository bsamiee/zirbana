use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::fs::Metadata;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use futures::future;
use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use semver::Version;
use tokio::task;
use validated::Validated;
use zirbana_build::WorkingTree;
use zirbana_docker::expiry::Sweep;
use zirbana_docker::images::Image;
use zirbana_docker::projects::removal::Scope;
use zirbana_docker::{Docker, DockerError};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_machine::Machine;
use zirbana_registry::AuthConfig;
use zirbana_service_manager::supervision::Logs;
use zirbana_service_manager::{InstalledService, ServiceError, ServiceManager};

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
        collect(home).await.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "cleanup could not finish"));
    }
}

pub async fn collect(home: EngineHome<'_>) -> Result<(), DeploymentError> {
    let bound = processors();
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
        let engines = plan(home, &observe(home).await?);
        tracing::info!(engines = engines.len(), "removing unused engines");
        let services = services(home);
        let (pruned, rotated) = tokio::join!(prune(home, engines), services.rotate_logs(RESOURCE_PREFIX, scope_of(home.scope())));
        NEVec::try_from_vec(pruned.err().into_iter().chain(rotated.err()).flatten().collect()).map_or(Ok(()), Err)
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
            Ok(docker) => (Some(docker), None),
            Err(DockerError::Stopped { .. }) => (None, None),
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
    let pruning = async {
        let EngineHome::User(_) = home else { return Ok(()) };
        let (built, recent) = (NAMESPACE.key(WorkloadLabel::Build), now - CLEANUP_INTERVAL);
        let is_needed = |held: &Image| held.label(&built).is_none() || !held.names.is_empty() || held.tagged.is_some_and(|tagged| tagged >= recent);
        Ok(docker.prune_images(is_needed, bound).await.map(drop)?)
    };
    DeploymentError::all(expired.err().map(DeploymentError::from).into_iter().chain(pruning.await.err()))
}

pub(super) async fn collect_sessions(docker: Option<&Docker>, home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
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

pub async fn observe(home: EngineHome<'_>) -> Result<EngineFiles, NEVec<ServiceError>> {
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

pub async fn prune(home: EngineHome<'_>, engines: BTreeSet<String>) -> Result<(), NEVec<ServiceError>> {
    let (folder, session) = (home.path(Location::Directory(Directory::Engine)), home.path(Location::Log { name: SESSION_NAME }));
    let pruned = task::spawn_blocking(move || {
        let removed = engines.into_iter().map(|version| existing(fs_err::remove_dir_all(folder.join(version))).map(drop));
        removed.chain([Logs::default().rotate(&session)]).map(|step| step.map_err(ServiceError::from)).collect::<Validated<(), _>>()
    });
    pruned.await.map_err(io::Error::from).map_err(ServiceError::from)?.ok()
}
