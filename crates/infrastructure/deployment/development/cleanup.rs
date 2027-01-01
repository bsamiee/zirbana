use core::time::Duration;
use core::{fmt, future::pending};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::nonpoison::Mutex;

use backon::{ConstantBuilder, Retryable};
use futures::future::{OptionFuture, join, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use tokio::task;
use tokio::time::Instant;
use zirbana::names::Name;
use zirbana_build::Archives;
use zirbana_docker::containers::files::Contents;
use zirbana_docker::expiry::Sweep;
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{Docker, DockerError, Project, ProjectClient};
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_filesystem::replacement::{Content, place};
use zirbana_filesystem::{Cache, existing};
use zirbana_service_manager::{ServiceGroup, ServiceId};

use super::checkouts::unlisted;
use super::sessions::{SessionScope, members};
use crate::DeploymentError;
use crate::application::workloads::revisions;
use crate::errors::both;
use crate::errors::failure::report;
use crate::host::docker::LocalEngine;
use crate::host::ownership::{NAMESPACE, home_identity};
use crate::host::paths::{EngineHome, Location};
use crate::host::processors;
use crate::machines::bootstrap::{cleanup_name, prune};
use crate::machines::daemons::service_prefix;
use crate::state::checkouts::{Records, recorded};

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Default)]
pub struct Removed {
    pub engines: BTreeSet<String>,
    pub checkouts: Vec<PathBuf>,
    pub readings: usize,
    #[serde(skip)]
    pub failures: Vec<DeploymentError>,
}

impl Removed {
    pub(crate) fn into_failures(self) -> Vec<DeploymentError> { self.failures }
}

impl fmt::Display for Removed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.engines.iter().try_for_each(|version| writeln!(out, "engine {version}"))?;
        self.checkouts.iter().try_for_each(|folder| writeln!(out, "checkout {}", folder.display()))?;
        (self.readings > 0).then(|| writeln!(out, "{} build readings", self.readings)).transpose().map(drop)
    }
}

struct Collection<'home> {
    home: EngineHome<'home>,
    now: Timestamp,
    deadline: Instant,
    removed: Mutex<Removed>,
}

impl Collection<'_> {
    async fn files(&self) {
        let pruning = [Location::Readings, Location::Descriptions].map(|location| Cache::prune(self.home.path(location)));
        let (pruned, readings) = join(prune(self.home), join_all(pruning)).await;
        let ((engines, failures), readings) = (self.settle(pruned), readings.into_iter().map(|pruned| self.settle(pruned)).sum());
        let mut removed = self.removed.lock();
        (removed.engines, removed.readings) = (engines, readings);
        removed.failures.extend(failures);
    }

    async fn objects(&self) {
        let (&Self { home, now, .. }, bound) = (self, processors());
        let selected = self.while_reconnecting(async || {
            let Some(docker) = LocalEngine::find(home)?.running().await? else { return Ok(None) };
            Ok(Some((docker.daemon_id().await?, docker)))
        });
        let selected = self.settle(selected.await);
        let (records, unread) = self.settle(Records::read(home).await);
        self.removed.lock().failures.extend(unread);
        let (engines, _) = self.settle(reach(home, &records, selected).await);
        let expiring = self.while_reconnecting(async || {
            let (identity, deadlines, engines) = (home_identity(home)?, home.path(Location::Deadlines), engines.values().cloned().collect::<Vec<_>>());
            Ok(Sweep { engines: &engines, namespace: &NAMESPACE, home: &identity, deadlines: &deadlines, now, bound }.remove_expired().await?)
        });
        let (expired, ended) = tokio::join!(expiring, self.while_reconnecting(async || SessionScope::clear_ended(home, &engines).await));
        self.settle(expired);
        self.settle(ended);
        let discarding = stream::iter(records.unfinished).for_each_concurrent(bound.get(), async |folder| self.settle(fs_err::tokio::remove_dir_all(folder).await));
        let retiring = stream::iter(records.projects).for_each_concurrent(bound.get(), async |(project, _)| {
            let project = Project::new(NAMESPACE, project);
            let retired = self.settle(self.while_reconnecting(async || self.retire(&engines, &project).await).await);
            self.removed.lock().checkouts.extend(retired);
        });
        tokio::join!(discarding, retiring);
    }

    async fn retire(&self, engines: &BTreeMap<String, Docker>, project: &Project) -> Result<Option<PathBuf>, DeploymentError> {
        let (&Self { home, now, .. }, bound) = (self, processors());
        let Some(holding) = LockFile::new(home.path(Location::CheckoutLock { project: &project.name })).try_lock(Access::Exclusive)? else { return Ok(None) };
        let state = recorded(home, &project.name).await?;
        let Some(checkout) = &state.checkout else { return Ok(None) };
        let root = Path::new(&checkout.folder);
        let engine = checkout.docker.as_ref().and_then(|docker| engines.get(&docker.daemon)).map(|docker| docker.project(project, bound));
        let is_expired = state.copy.as_ref().and_then(|copy| copy.expires).is_some_and(|expires| expires <= now);
        if !is_expired && !checkout.is_gone().await? {
            let discarding = engine.as_ref().map(|docker| discard_builds(docker, home));
            return OptionFuture::from(discarding).await.transpose().map(|_| None);
        }
        let None = members(home, &project.name).await? else { return Ok(None) };
        let incomplete = |source: DeploymentError| source.during(format!("finish Docker cleanup for checkout `{}`. Rerun `zirbana prune`", root.display()));
        let observed = match &engine {
            None => checkout.require(None).map(|()| None)?,
            Some(docker) => Some((docker, docker.observe().await.map_err(|failures| incomplete(failures.into()))?)),
        };
        ServiceGroup { bound, ..home.services().group(&service_prefix(project)) }.reconcile(&[]).await?;
        let records = home.path(Location::Checkout { project: &project.name });
        if let Some((docker, inventory)) = observed {
            let expired = inventory.volumes.iter().filter(|volume| is_expired && project.owns(Some(&volume.labels)));
            let removing = async {
                docker.apply(docker.plan(&Desired { .. }, &inventory)?).await?;
                DeploymentError::settled::<(), ()>(expired.map(async |volume| Ok(docker.remove_observed_volume(volume).await?))).await?;
                discard_builds(docker, home).await
            };
            removing.await.map_err(incomplete)?;
            inventory.volumes_complete.ok_or_else(|| unlisted(root, &records))?;
            match inventory.volumes.iter().map(|volume| &volume.name).join(" ") {
                _ if is_expired => tracing::warn!(folder = %root.display(), "the copy in this checkout reached its expiry, so its data is removed"),
                volumes if volumes.is_empty() => (),
                volumes => {
                    tracing::warn!(folder = %root.display(), volumes, "the checkout is gone and its volumes remain until `docker volume rm` removes them");
                    return Ok(None);
                }
            }
        }
        let receipts = state.volumes.iter().filter(|volume| volume.id().is_some()).map(|volume| home.path(Location::Volumes).join(volume.name()));
        let forgotten = receipts.chain([records]).map(|path| (path, Content::Absent)).collect::<Vec<_>>();
        let forgetting = task::spawn_blocking(move || {
            let _holding = holding;
            place(forgotten)
        });
        forgetting.await.map_err(io::Error::from)??;
        Ok(Some(root.to_owned()))
    }

    fn settle<T: Default>(&self, outcome: Result<T, impl Into<DeploymentError>>) -> T {
        outcome.unwrap_or_else(|failure| {
            self.removed.lock().failures.push(failure.into());
            T::default()
        })
    }

    async fn while_reconnecting<T>(&self, work: impl AsyncFn() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let has_lost_docker = |failure: &DeploymentError| failure.causes().any(|cause| cause.find().is_some_and(DockerError::is_disconnected));
        let pauses = ConstantBuilder::default().with_delay(Duration::from_secs(2)).without_max_times();
        (|| work()).retry(pauses).when(|failure| has_lost_docker(failure) && Instant::now() < self.deadline).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn collect(home: EngineHome<'_>, stop: impl Future<Output = DeploymentError>) -> Result<Removed, DeploymentError> {
    let lock = home.path(Location::MaintenanceLock);
    let Some(_holding) = LockFile::new(&lock).try_lock(Access::Exclusive)? else {
        tracing::info!(lock = %lock.display(), "cleanup is running");
        return Ok(Removed::default());
    };
    let patience = match home {
        EngineHome::System => Duration::from_mins(1),
        EngineHome::User(_) => Duration::ZERO,
    };
    let collection = Collection { home, now: Timestamp::now(), deadline: Instant::now() + patience, removed: Mutex::default() };
    let collecting = join(collection.files(), Box::pin(collection.objects()));
    tokio::select! {
        biased;
        stopped = stop => collection.settle(Err(stopped)),
        ((), ()) = collecting => (),
    }
    Ok(collection.removed.into_inner())
}

pub(crate) async fn collect_if_due(folder: &Path) {
    let home = EngineHome::User(folder);
    let timer = home.services().status(&ServiceId::new(cleanup_name(home), home.scope())).await.unwrap_or_else(|failure| {
        tracing::warn!(error = %Report::new(failure), "could not observe the cleanup timer");
        None
    });
    match timer {
        Some(timer) if timer.is_active() && timer.enabled != Some(false) => (),
        Some(_) | None => {
            let collected = Box::pin(collect(home, pending())).await.and_then(|removed| DeploymentError::all(removed.failures));
            collected.unwrap_or_else(|failure| tracing::warn!(error = %failure, "cleanup could not finish"));
        }
    }
}

pub(super) async fn reach(home: EngineHome<'_>, records: &Records, selected: Option<(String, Docker)>) -> io::Result<(BTreeMap<String, Docker>, BTreeMap<PathBuf, DockerError>)> {
    let current = selected.as_ref().and_then(|(_, docker)| docker.host().local_socket());
    let bound = records.projects.iter().filter_map(|(_, checkout)| Some(checkout.docker.as_ref()?.socket.clone()));
    let reading = SessionScope::recorded(home).await?.into_iter().map(async |scope| existing(fs_err::tokio::read_link(scope.path("docker")).await));
    let mut sockets = join_all(reading).await.into_iter().filter_map(Result::transpose).collect::<io::Result<BTreeSet<_>>>()?;
    sockets.extend(bound);
    sockets.retain(|socket| Some(socket.as_path()) != current);
    let reaching = sockets.into_iter().map(async |socket| {
        let answer = async {
            let docker = Docker::connect(zirbana_docker::Host::socket(&socket))?;
            Ok::<_, DockerError>((docker.daemon_id().await?, docker))
        };
        let answered = answer.await;
        answered.map_err(|silence| {
            tracing::debug!(error = %Report::new(&silence), socket = %socket.display(), "the engine of a checkout does not answer");
            (socket, silence)
        })
    });
    let (answering, silent): (Vec<_>, Vec<_>) = join_all(reaching).await.into_iter().partition_result();
    Ok((answering.into_iter().chain(selected).collect(), silent.into_iter().collect()))
}

pub(super) async fn discard_builds(docker: &ProjectClient, home: EngineHome<'_>) -> Result<(), DeploymentError> {
    let project = &docker.project;
    let archives = Archives { folder: home.path(Location::Revisions { project: &project.name }) };
    let (folder, released) = (format!("{NAMESPACE}/{}/", project.name), Mutex::new(Vec::new()));
    let is_built = |name: &str| name.parse::<Reference>().ok().filter(|image| image.tag().is_some() && image.repository().strip_prefix(&*folder).is_some_and(|app| app.parse::<Name>().is_ok()));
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
    let images = docker.prune_images(|_, name| is_built(name).is_none_or(is_held), docker.concurrency).await;
    drop(released);
    let retaining = async {
        let observing = async { Ok::<_, DeploymentError>(docker.observe().await?) };
        let (observed, registered) = tokio::join!(observing, revisions(home, project));
        let (observed, registered) = both(observed, registered)?;
        let running = observed.contents.values().filter_map(Contents::revision);
        Ok::<_, DeploymentError>(archives.retain(running.chain(&registered)).await?)
    };
    let (images, ()) = both(images.map_err(DeploymentError::from), retaining.await)?;
    tracing::info!(project = project.name, images = images.len(), "removed the images that no session needs");
    Ok(())
}
