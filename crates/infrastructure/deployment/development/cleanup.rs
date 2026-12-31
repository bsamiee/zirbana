use core::time::Duration;
use core::{fmt, future::pending, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::nonpoison::Mutex;

use backon::{ConstantBuilder, Retryable};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task;
use tokio::time::Instant;
use zirbana::names::Name;
use zirbana_build::Archives;
use zirbana_docker::containers::files::Contents;
use zirbana_docker::expiry::Sweep;
use zirbana_docker::projects::plan::{Desired, at_once};
use zirbana_docker::{Docker, DockerError, Project, ProjectClient};
use zirbana_filesystem::Cache;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_filesystem::replacement::{Content, place};
use zirbana_service_manager::ServiceId;

use super::checkouts::CheckoutError;
use super::sessions::{SessionScope, members};
use crate::DeploymentError;
use crate::application::workloads::revisions;
use crate::errors::both;
use crate::host::docker::LocalEngine;
use crate::host::ownership::{NAMESPACE, home_identity};
use crate::host::paths::{EngineHome, Location};
use crate::host::processors;
use crate::machines::bootstrap::{cleanup_name, prune};
use crate::machines::daemons::service_prefix;
use crate::state::checkouts::{Records, recorded};
use crate::state::copies::DataCopy;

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

impl Removed {
    fn and(mut self, Self { engines, checkouts, readings, failures }: Self) -> Self {
        self.engines.extend(engines);
        self.checkouts.extend(checkouts);
        self.failures.extend(failures);
        Self { readings: self.readings + readings, ..self }
    }
}

struct Collection<'home> {
    home: EngineHome<'home>,
    now: Timestamp,
    deadline: Instant,
    removals: UnboundedSender<Removed>,
}

impl Collection<'_> {
    fn record(&self, removed: Removed) { drop(self.removals.send(removed)); }

    fn settle<T: Default>(&self, outcome: Result<T, impl Into<DeploymentError>>) -> T {
        outcome.unwrap_or_else(|failure| {
            self.record(Removed { failures: vec![failure.into()], ..Removed::default() });
            T::default()
        })
    }

    async fn while_reconnecting<T>(&self, work: impl AsyncFn() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let has_lost_docker = |failure: &DeploymentError| failure.leaves(None).any(|(_, leaf)| leaf.find::<DockerError>().is_some_and(DockerError::is_disconnected));
        let pauses = ConstantBuilder::default().with_delay(Duration::from_secs(2)).without_max_times();
        (|| work()).retry(pauses).when(|failure| has_lost_docker(failure) && Instant::now() < self.deadline).await
    }

    async fn engines(&self) { self.record(self.settle(prune(self.home).await.map(|(engines, failures)| Removed { engines, failures, ..Removed::default() }))); }

    async fn readings(&self) {
        for location in [Location::Readings, Location::Descriptions] {
            self.record(Removed { readings: self.settle(Cache::prune(self.home.path(location)).await), ..Removed::default() });
        }
    }

    async fn objects(&self) {
        let (&Self { home, now, .. }, bound) = (self, processors());
        let selecting = async || {
            let answering = async {
                let docker = LocalEngine::find(home)?.host().answer(Duration::ZERO).await?;
                Ok::<_, DockerError>((docker.daemon_id().await?, docker))
            };
            match answering.await {
                Err(failure) if failure.is_stopped() => Ok(None),
                answered => Ok::<_, DeploymentError>(Some(answered?)),
            }
        };
        let selected = self.settle(self.while_reconnecting(selecting).await);
        let (records, failures) = Records::read(home).await.unwrap_or_else(|failure| (Records::default(), vec![failure]));
        self.record(Removed { failures, ..Removed::default() });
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
            self.record(Removed { checkouts: retired.into_iter().collect(), ..Removed::default() });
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
        let is_expired = state.copy.as_ref().and_then(DataCopy::published).and_then(|copy| copy.expires).is_some_and(|expires| expires <= now);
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
        home.services().reconcile(&service_prefix(project), &[], |_| true, bound).await?;
        let records = home.path(Location::Checkout { project: &project.name });
        if let Some((docker, inventory)) = observed {
            let expired = inventory.volumes.iter().filter(|volume| is_expired && project.owns(Some(&volume.labels)));
            let desired = Desired { removed_volumes: expired.map(|volume| volume.name.clone()).collect(), .. };
            let removing = async {
                docker.apply(docker.plan(&desired, &inventory)?, at_once).await.into_result()?;
                discard_builds(docker, home).await
            };
            removing.await.map_err(incomplete)?;
            inventory.volumes_complete.ok_or_else(|| CheckoutError::Volumes { root: root.to_owned(), records: records.clone() })?;
            match inventory.volumes.iter().map(|volume| &volume.name).join(" ") {
                _ if is_expired => tracing::warn!(folder = %root.display(), "the copy in this checkout reached its expiry, so its data is removed"),
                volumes if volumes.is_empty() => (),
                volumes => {
                    tracing::warn!(folder = %root.display(), volumes, "the checkout is gone and its volumes remain until `docker volume rm` removes them");
                    return Ok(None);
                }
            }
        }
        let receipts = state.volumes.named.values().map(|volume| home.path(Location::Volumes).join(&volume.volume));
        let forgotten = receipts.chain([records]).map(|path| (path, Content::Absent)).collect::<Vec<_>>();
        let forgetting = task::spawn_blocking(move || {
            let _holding = holding;
            place(forgotten)
        });
        forgetting.await.map_err(io::Error::from)??;
        Ok(Some(root.to_owned()))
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
        Some(_) | None => {
            let collected = Box::pin(collect(home, pending::<()>())).await.and_then(|(removed, _)| DeploymentError::all(removed.failures));
            collected.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "cleanup could not finish"));
        }
    }
}

pub async fn collect<Stop>(home: EngineHome<'_>, stop: impl Future<Output = Stop>) -> Result<(Removed, Option<Stop>), DeploymentError> {
    let lock = home.path(Location::MaintenanceLock);
    let Some(_holding) = LockFile::new(&lock).try_lock(Access::Exclusive)? else {
        tracing::info!(lock = %lock.display(), "cleanup is running");
        return Ok((Removed::default(), None));
    };
    let patience = match home {
        EngineHome::System => Duration::from_mins(1),
        EngineHome::User(_) => Duration::ZERO,
    };
    let (removals, mut removed) = unbounded_channel();
    let collection = Collection { home, now: Timestamp::now(), deadline: Instant::now() + patience, removals };
    let collecting = async { tokio::join!(collection.engines(), collection.readings(), Box::pin(collection.objects())) };
    let stopped = tokio::select! {
        biased;
        stopped = stop => Some(stopped),
        ((), (), ()) = collecting => None,
    };
    Ok((iter::from_fn(|| removed.try_recv().ok()).fold(Removed::default(), Removed::and), stopped))
}

// --- [ENGINES]

pub(super) async fn reach(home: EngineHome<'_>, records: &Records, selected: Option<(String, Docker)>) -> io::Result<(BTreeMap<String, Docker>, BTreeMap<PathBuf, DockerError>)> {
    let current = selected.as_ref().and_then(|(_, docker)| docker.host().local_socket());
    let bound = records.projects.iter().filter_map(|(_, checkout)| Some(checkout.docker.as_ref()?.socket.clone()));
    let mut sockets = SessionScope::docker_sockets(home).await?;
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

// --- [BUILDS]

pub(super) async fn discard_builds(docker: &ProjectClient, home: EngineHome<'_>) -> Result<(), DeploymentError> {
    let project = &docker.project;
    let archives = Archives::new(home.path(Location::Revisions { project: &project.name }));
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
