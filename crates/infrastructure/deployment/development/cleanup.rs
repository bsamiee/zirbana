use core::fmt;
use core::num::NonZero;
use core::time::Duration;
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
use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use tokio::task;
use tokio_util::sync::CancellationToken;
use zirbana_docker::expiry::Sweep;
use zirbana_docker::projects::removal::Scope;
use zirbana_docker::{Docker, Project};
use zirbana_filesystem::locks::{Access, Condition, Lock};
use zirbana_filesystem::{Cache, existing};
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Logs;
use zirbana_service_manager::{InstalledService, ServiceError, ServiceManager};

use crate::application::archives::Archives;
use crate::application::image;
use crate::development::docker::LocalEngine;
use crate::development::{checkouts, sessions};
use crate::errors::both;
use crate::host::ownership::{NAMESPACE, home_identity};
use crate::host::paths::{EngineHome, Location, RESOURCE_PREFIX, SESSION_NAME};
use crate::host::processors;
use crate::machines::bootstrap::cleanup_name;
use crate::machines::daemons::manager;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct EngineFiles {
    pub engines: BTreeMap<String, PathBuf>,
    pub current: Option<PathBuf>,
    pub services: Vec<InstalledService>,
}

#[derive(Debug, Default, Deserialize, Serialize, schemars::JsonSchema)]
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
    match timer {
        Some(timer) if timer.is_active() && timer.enabled != Some(false) => (),
        _ => {
            let collected = Box::pin(collect(home, &CancellationToken::new())).await.and_then(|removed| DeploymentError::all(removed.failures));
            collected.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "cleanup could not finish"));
        }
    }
}

pub async fn collect(home: EngineHome<'_>, stop: &CancellationToken) -> Result<Removed, DeploymentError> {
    let bound = processors();
    let lock = home.path(Location::MaintenanceLock);
    let Some(_holding) = Lock::acquire_if_async(lock.as_path(), Access::Exclusive, Condition::Free).await? else {
        tracing::info!(lock = %lock.display(), "cleanup is running");
        return Ok(Removed::default());
    };
    let now = Timestamp::now();
    let installation = home.path(Location::InstallLock);
    let pruning = async {
        let engines = plan(home, &observe(home).await?);
        let services = services(home);
        let ((engines, failed), rotated) = tokio::join!(prune(home, engines), services.rotate_logs(RESOURCE_PREFIX, home.scope()));
        Ok((engines, failed.into_iter().chain(rotated.err().into_iter().flatten()).collect::<Vec<_>>()))
    };
    let services = Machine::Local.while_locked(&installation, home.scope().into(), pruning, |failed| NEVec::new(ServiceError::from(failed)));
    let caches = Cache::prune(home.path(Location::Readings));
    let reaching = async {
        let selecting = async { checkouts::identified(LocalEngine::find(home)?.host().answer(Duration::ZERO).await?).await };
        let (selected, unreachable) = match selecting.await {
            Ok(docker) => (Some(docker), None),
            Err(failure) if failure.is_stopped() => (None, None),
            Err(failure) => (None, Some(DeploymentError::from(failure))),
        };
        let (records, unread) = checkouts::Records::read(home).await.unwrap_or_else(|failure| (checkouts::Records::default(), vec![failure]));
        let (engines, unread_endpoints) = records.engines(home, selected).await;
        let connected = engines.values().cloned().collect::<Vec<_>>();
        let (expired, sessions) = tokio::join!(expire(&connected, home, now, bound), collect_sessions(&engines, home, bound));
        let failures = unreachable.into_iter().chain(unread_endpoints).chain(unread).chain(expired.err()).chain(sessions.err()).collect::<Vec<_>>();
        (records, engines, failures)
    };
    let objects = async {
        let (records, engines, unfinished) = stop.run_until_cancelled(Box::pin(reaching)).await.unwrap_or_default();
        (records.collect(&engines, home, now, bound, stop).await, unfinished)
    };
    let (services, caches, ((checkouts, kept), unfinished)) = tokio::join!(stop.run_until_cancelled(services), stop.run_until_cancelled(caches), Box::pin(objects));
    let (engines, failed) = services.map_or_default(|pruned| pruned.unwrap_or_else(|failures| (BTreeSet::new(), failures.into_iter().collect())));
    let (readings, unread) = caches.map_or_default(|pruned| pruned.map_or_else(|failure| (0, Some(failure.into())), |readings| (readings, None)));
    Ok(Removed { engines, checkouts, readings, failures: failed.into_iter().map(DeploymentError::from).chain(unread).chain(unfinished).chain(kept).collect() })
}

pub(super) async fn discard_unneeded(home: EngineHome<'_>, docker: &Docker, project: &Project, needed: &[Digest], bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let (images, archives) = tokio::join!(image::discard_unneeded(docker, project, &[], needed, true, bound), Archives { home, project }.discard_unneeded(docker, bound));
    both(images, archives).map(drop)
}

async fn expire(engines: &[Docker], home: EngineHome<'_>, now: Timestamp, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let (identity, deadlines) = (home_identity(home)?, home.path(Location::Deadlines));
    Ok(Sweep { engines, namespace: &NAMESPACE, home: &identity, deadlines: &deadlines, now, bound }.remove_expired().await?)
}

pub(super) async fn remembered(home: EngineHome<'_>) -> Result<(Vec<PathBuf>, Vec<DeploymentError>), DeploymentError> {
    let listed = entries(home.path(Location::Sessions)).await?;
    let receipts = listed.iter().filter(|(path, metadata)| metadata.is_symlink() && path.extension() == Some("docker".as_ref()));
    let reading = receipts.map(async |(path, _)| existing(fs_err::tokio::read_link(path).await).map_err(DeploymentError::from));
    Ok(join_all(reading).await.into_iter().filter_map(Result::transpose).partition_result())
}

pub(super) async fn collect_sessions<'held>(engines: impl IntoIterator<Item = (&'held String, &'held Docker)>, home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let identity = home_identity(home)?;
    let listing = join_all(engines.into_iter().map(async |(daemon, docker)| {
        let prefix = sessions::prefix(daemon);
        let mut scopes = docker.engines(const { &NAMESPACE }, &identity).await?;
        scopes.retain(|name| name.starts_with(&prefix));
        Ok::<_, DeploymentError>((prefix, docker, scopes))
    }));
    let (sockets, listed) = future::join(entries(home.path(Location::Sessions)), listing).await;
    let sockets = sockets?;
    let sockets = sockets.iter().filter_map(|(path, metadata)| {
        let name = path.file_name()?.to_str()?;
        match metadata.file_type() {
            kind if kind.is_socket() => name.strip_suffix(".sock"),
            kind if kind.is_symlink() => name.strip_suffix(".docker"),
            _ => None,
        }
    });
    let (held, unread): (Vec<_>, Vec<_>) = listed.into_iter().partition_result();
    let scopes = held.iter().flat_map(|(_, _, scopes)| scopes).map(String::as_str).chain(sockets).filter(|name| sessions::is_scope(name)).unique();
    let ending = scopes.map(async |name| {
        let endpoint = sessions::endpoint(home, name);
        let locks = endpoint.try_reclaim().map_err(|source| DeploymentError::foreign(FailureClass::Unavailable, source))?;
        let engine = held.iter().find(|(prefix, ..)| name.starts_with(prefix));
        let cleaning = locks.zip(engine).map(async |(_locks, (_, docker, running))| {
            let scope = Scope { namespace: &NAMESPACE, home: &identity, engine: name, session: None };
            future::OptionFuture::from(running.contains(name).then(|| docker.remove_scope(scope, bound))).await.transpose()?;
            sessions::discard_apps(home, name, docker, bound).await?;
            existing(fs_err::tokio::remove_file(endpoint.socket.with_extension("docker")).await)?;
            Ok::<_, DeploymentError>(())
        });
        future::OptionFuture::from(cleaning).await.transpose().map(drop)
    });
    let ended = join_all(ending).await;
    DeploymentError::all(unread.into_iter().chain(ended.into_iter().filter_map(Result::err)))
}

// --- [ENGINE_FILES]

pub(super) fn services(home: EngineHome<'_>) -> ServiceManager {
    match home {
        EngineHome::User(folder) => manager(Machine::Local, folder),
        EngineHome::System => manager(Machine::Local, Path::new("/")),
    }
}

pub(crate) async fn entries(folder: PathBuf) -> Result<Vec<(PathBuf, Metadata)>, ServiceError> {
    let listed = task::spawn_blocking(move || {
        let listing = existing(fs_err::read_dir(&folder))?.into_iter().flatten();
        listing.filter_map(|read| existing(read.and_then(|entry| entry.metadata().map(|metadata| (entry.path(), metadata)))).transpose()).collect::<io::Result<Vec<_>>>()
    });
    Ok(listed.await.map_err(io::Error::from)??)
}

async fn observe(home: EngineHome<'_>) -> Result<EngineFiles, NEVec<ServiceError>> {
    let supervised = services(home);
    let (engines, installed) = future::join(entries(home.path(Location::Engines)), supervised.installed(RESOURCE_PREFIX, home.scope())).await;
    let engines = engines?.into_iter().filter(|(path, metadata)| metadata.is_dir() && path.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
    let engines = engines.filter_map(|(path, _)| path.file_name()?.to_str().map(|version| (version.to_owned(), home.path(Location::Engine { version })))).collect::<BTreeMap<_, _>>();
    let current = fs_err::read_link(home.path(Location::CurrentVersion)).ok().and_then(|version| engines.get(version.to_str()?).cloned());
    Ok(EngineFiles { engines, current, services: installed? })
}

#[must_use]
pub fn plan(home: EngineHome<'_>, EngineFiles { engines, current, services }: &EngineFiles) -> BTreeSet<String> {
    let complete = services.iter().all(|service| service.command.is_some());
    let words = services.iter().filter_map(|service| service.command.as_ref()).flatten().map(Path::new).collect::<BTreeSet<_>>();
    let uses_current = words.contains(home.path(Location::CurrentEngine).as_path());
    let selected = current.as_deref().filter(|_| uses_current);
    let known_engines = complete && (!uses_current || selected.is_some());
    engines.iter().filter(|(_, engine)| known_engines && !words.contains(engine.as_path()) && selected != Some(engine.as_path())).map(|(version, _)| version.clone()).collect()
}

async fn prune(home: EngineHome<'_>, engines: BTreeSet<String>) -> (BTreeSet<String>, Vec<ServiceError>) {
    let (folder, session) = (home.path(Location::Engines), home.path(Location::Log { name: SESSION_NAME }));
    let pruned = task::spawn_blocking(move || {
        let (removed, failed): (BTreeSet<_>, Vec<_>) = engines.into_iter().map(|version| existing(fs_err::remove_dir_all(folder.join(&version))).map(|_| version)).partition_result();
        (removed, failed.into_iter().chain(Logs::default().rotate(&session).err()).map(ServiceError::from).collect())
    });
    pruned.await.unwrap_or_else(|failure| (BTreeSet::new(), vec![io::Error::from(failure).into()]))
}
