use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::nonpoison::Mutex;

use futures::future;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use zirbana::names::Name;
use zirbana_build::Archives;
use zirbana_docker::containers::files::Contents;
use zirbana_docker::expiry::Sweep;
use zirbana_docker::projects::removal::Scope;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_filesystem::{Cache, entries, existing};
use zirbana_service_manager::ServiceId;

use crate::application::workloads::revisions;
use crate::development::{checkouts, sessions};
use crate::errors::both;
use crate::host::docker::LocalEngine;
use crate::host::ownership::{NAMESPACE, home_identity};
use crate::host::paths::{EngineHome, Location};
use crate::host::processors;
use crate::machines::bootstrap::{cleanup_name, prune};
use crate::state::checkouts::Records;
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const RECONNECTING: Duration = Duration::from_mins(1);

const PAUSE: Duration = Duration::from_secs(2);

// --- [TYPES] ---------------------------------------------------------------------------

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
    let timer = home.services().status(&ServiceId::new(cleanup_name(home), home.scope())).await.unwrap_or_else(|failure| {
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
    let Some(_holding) = LockFile::new(&lock).try_lock(Access::Exclusive)? else {
        tracing::info!(lock = %lock.display(), "cleanup is running");
        return Ok(Removed::default());
    };
    let now = Timestamp::now();
    let caches = Cache::prune(home.path(Location::Readings));
    let reaching = async || {
        let selecting = async { checkouts::identified(LocalEngine::find(home)?.host().answer(Duration::ZERO).await?).await };
        let (selected, unreachable) = match selecting.await {
            Ok(docker) => (Some(docker), None),
            Err(failure) if failure.is_stopped() => (None, None),
            Err(failure) => (None, Some(DeploymentError::from(failure))),
        };
        let (records, unread) = Records::read(home).await.unwrap_or_else(|failure| (Records::default(), vec![failure]));
        let (engines, unread_endpoints) = records.engines(home, selected).await;
        let connected = engines.values().cloned().collect::<Vec<_>>();
        let (expired, sessions) = tokio::join!(expire(&connected, home, now, bound), collect_sessions(&engines, home, bound));
        let failures = unreachable.into_iter().chain(unread_endpoints).chain(unread).chain(expired.err()).chain(sessions.err()).collect::<Vec<_>>();
        (records, engines, failures)
    };
    let objects = async {
        let patience = if matches!(home, EngineHome::System) { RECONNECTING } else { Duration::ZERO };
        let (deadline, mut removed) = (Instant::now() + patience, Vec::new());
        loop {
            let (records, engines, unfinished) = stop.run_until_cancelled(Box::pin(reaching())).await.unwrap_or_default();
            let (checkouts, kept) = records.collect(&engines, home, now, bound, stop).await;
            removed.extend(checkouts);
            let failures = unfinished.into_iter().chain(kept).collect::<Vec<_>>();
            let is_final = !failures.iter().any(has_lost_docker) || Instant::now() >= deadline;
            if is_final || stop.run_until_cancelled(sleep(PAUSE)).await.is_none() {
                break (removed, failures);
            }
        }
    };
    let (engines, caches, (checkouts, unfinished)) = tokio::join!(stop.run_until_cancelled(prune(home)), stop.run_until_cancelled(caches), Box::pin(objects));
    let (engines, failed) = engines.map_or_default(|pruned| pruned.unwrap_or_else(|failure| (BTreeSet::new(), vec![failure])));
    let (readings, unread) = caches.map_or_default(|pruned| pruned.map_or_else(|failure| (0, Some(failure.into())), |readings| (readings, None)));
    Ok(Removed { engines, checkouts, readings, failures: failed.into_iter().chain(unread).chain(unfinished).collect() })
}

fn has_lost_docker(failure: &DeploymentError) -> bool { failure.leaves(None).any(|(_, leaf)| leaf.find::<DockerError>().is_some_and(DockerError::is_disconnected)) }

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

// --- [BUILDS]

pub(super) async fn discard_builds(docker: &Docker, home: EngineHome<'_>, project: &Project, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let archives = Archives::new(home.path(Location::Revisions { project: &project.name }));
    let images = discard_images(docker, project, &archives, bound).await;
    let discarding = async {
        let observing = async { Ok::<_, DeploymentError>(docker.observe_project(project, bound).await?) };
        let (observed, registered) = tokio::join!(observing, revisions(home, project));
        let (observed, registered) = both(observed, registered)?;
        let running = observed.contents.values().filter_map(Contents::revision);
        Ok::<_, DeploymentError>(archives.retain(running.chain(&registered)).await?)
    };
    both(images, discarding.await).map(drop)
}

async fn discard_images(docker: &Docker, project: &Project, archives: &Archives, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let (folder, released) = (format!("{NAMESPACE}/{}/", project.name), Mutex::new(Vec::new()));
    let is_held = |image: Reference| match archives.release_image(&image) {
        Ok(None) => true,
        Ok(Some(lock)) => {
            released.lock().push(lock);
            false
        }
        Err(failure) => {
            tracing::warn!(%image, error = %failure, "keeps an image, as it is unknown whether a session needs it");
            true
        }
    };
    let built = |name: &str| name.parse::<Reference>().ok().filter(|image| image.tag().is_some() && image.repository().strip_prefix(&*folder).is_some_and(|app| app.parse::<Name>().is_ok()));
    let pruned = docker.prune_images(|_, name| built(name).is_none_or(is_held), bound).await?;
    tracing::info!(project = project.name, images = pruned.len(), "removed the images that no session needs");
    Ok(())
}
