use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::{io, os::unix::fs::MetadataExt};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use object_store::memory::InMemory;
use serde::{Deserialize, Serialize};
use tokio::task;
use tokio_util::sync::CancellationToken;
use zirbana::literal;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL};
use zirbana_docker::containers::name_of;
use zirbana_docker::{Docker, DockerError, Project, projects::plan::Plan};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Condition, Lock};
use zirbana_filesystem::replacement::{Content, place};
use zirbana_state::{Holder, Scope, StateFailure};
use zirbana_terminal::process::line;

use super::cleanup::{discard_unneeded, entries, remembered, services};
use super::docker::LocalEngine;
use super::sessions;
use super::writers::Writers;
use crate::DeploymentError;
use crate::host::Host;
use crate::host::ownership::{NAMESPACE, checkout};
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::service_prefix;
use crate::state::copies::DataCopy;
use crate::state::{Claim, ClaimStore, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Checkout {
    pub folder: OsString,
    pub disk: Option<OsString>,
    pub docker: Option<CheckoutDocker>,
    pub guest: Option<zirbana::local::Docker>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ports: BTreeMap<Address, NonZero<u16>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub container_ports: BTreeMap<Address, NonZero<u16>> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "Writers::is_empty")]
    pub paused: Writers = Writers { containers: BTreeSet::new(), daemons: BTreeSet::new() },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckoutDocker {
    pub daemon: String,
    pub socket: PathBuf,
}

#[derive(Debug, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("checkout {} uses Docker engine {} at {} in place of {former}\n", folder.display(), docker.daemon, docker.socket.display())]
pub struct Rebound {
    pub folder: PathBuf,
    pub former: String,
    pub docker: CheckoutDocker,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CheckoutError {
    #[error("checkout `{0}` uses Docker engine `{expected}`, last reached at `{1}`. Found instead: {observed}. \
        Start the engine, or select its socket with DOCKER_HOST. If it was reset or removed, `zirbana rebind {2}` gives up its data",
        .root.display(), .socket.display(), line([OsStr::new(expected), OsStr::new("--folder"), root.as_os_str()]))]
    Daemon { root: PathBuf, expected: String, socket: PathBuf, observed: String },
    #[error("Docker engine `{}` answers at `{}` and still holds {objects} of checkout `{}`. \
        Select that socket with DOCKER_HOST to keep the data, or remove these objects there first", .docker.daemon, .docker.socket.display(), .root.display())]
    Held { root: PathBuf, docker: CheckoutDocker, objects: String },
    #[error("no readable record binds checkout `{}` to Docker engine `{engine}`", .root.display())]
    Unbound { root: PathBuf, engine: String },
    #[error("the Docker engine for checkout `{}` did not report its native ID. Select a socket reporting an ID before changing Docker workloads", .root.display())]
    Identity { root: PathBuf },
    #[error("checkout `{}` holds no data that this backend can copy. Run `zirbana up` there first", .root.display())]
    Empty { root: PathBuf },
    #[error("a session of checkout `{}` is running. End its `up` and `exec` before you copy data into it", .root.display())]
    InUse { root: PathBuf },
    #[error("checkout `{}` already holds {}. State `--replace` to give up what is there", .root.display(), .resources.iter().format(", "))]
    Occupied { root: PathBuf, resources: BTreeSet<Address> },
    #[error("checkout `{}` also holds {}, which this copy leaves alone. Expiry removes all data of a checkout, so leave out `--expire`", .root.display(), .resources.iter().format(", "))]
    Mixed { root: PathBuf, resources: BTreeSet<Address> },
    #[error("incomplete Docker volume list for `{}`. Records remain at `{}`. Repeat the command once its engine lists them all", .root.display(), .records.display())]
    Volumes { root: PathBuf, records: PathBuf },
}

impl CheckoutDocker {
    fn reached(docker: &Docker, id: Option<&str>, root: &Path) -> Result<Self, CheckoutError> {
        docker
            .host()
            .local_socket()
            .zip(id.filter(|text| !text.is_empty()))
            .map(|(socket, daemon)| Self { daemon: daemon.to_owned(), socket: socket.to_owned() })
            .ok_or_else(|| CheckoutError::Identity { root: root.to_owned() })
    }
}

impl Checkout {
    pub(crate) fn without_session(self) -> Self { Self { ports: self.ports.into_iter().chain(self.container_ports.clone()).collect(), ..self } }

    pub(crate) fn require(&self, id: Option<&str>) -> Result<(), CheckoutError> {
        let id = id.filter(|text| !text.is_empty());
        let foreign = self.docker.as_ref().filter(|held| id != Some(held.daemon.as_str()));
        foreign.map_or(Ok(()), |CheckoutDocker { daemon, socket }| {
            Err(CheckoutError::Daemon { root: PathBuf::from(&self.folder), expected: daemon.clone(), socket: socket.clone(), observed: id.unwrap_or("no engine that states its ID").to_owned() })
        })
    }

    pub(crate) fn bound(self, docker: &Docker, id: Option<&str>) -> Result<Self, CheckoutError> {
        self.require(id)?;
        let binding = CheckoutDocker::reached(docker, id, self.folder.as_ref())?;
        Ok(Self { docker: Some(binding), ..self })
    }

    async fn retirement(&self, expiry: Option<Timestamp>, now: Timestamp) -> io::Result<Option<Retirement>> {
        match expiry {
            Some(expiry) if expiry <= now => Ok(Some(Retirement::Expired)),
            Some(_) | None => Ok(self.is_gone().await?.then_some(Retirement::Gone)),
        }
    }

    pub(super) async fn is_gone(&self) -> io::Result<bool> {
        let (folder, disk) = (self.folder.clone(), self.disk.clone());
        let judging = task::spawn_blocking(move || {
            let is_absent = existing(fs_err::metadata(folder))?.is_none();
            let is_mounted = |recorded: OsString| existing(mounted_at(recorded.as_ref())).map(|found| found.flatten() == Some(recorded));
            Ok::<_, io::Error>(is_absent && disk.map_or(Ok(true), is_mounted)?)
        });
        judging.await?
    }
}

#[derive(Clone, Copy)]
enum Retirement {
    Gone,
    Expired,
}

#[derive(Debug, Clone)]
pub(crate) struct Stack {
    pub(crate) project: Project,
    pub(crate) store: ClaimStore,
    lock: Option<PathBuf>,
}

impl Stack {
    pub(crate) fn checkout(document: &Document, host: &Host) -> Self {
        let project = checkout(&document.backend, &host.root);
        let lock = EngineHome::User(&host.home).path(Location::CheckoutLock { project: &project.name });
        Self { project, store: ClaimStore::local(document, host), lock: Some(lock) }
    }

    pub(crate) fn temporary(document: &Document, project: Project) -> Self { Self { project, store: ClaimStore::new(InMemory::new(), &document.backend, None), lock: None } }

    pub(crate) async fn claim(&self, host: &Host, guest: Option<zirbana::local::Docker>) -> Result<(Option<Lock>, Claim), DeploymentError> {
        let holding = OptionFuture::from(self.lock.clone().map(|lock| Lock::acquire_async(lock, Access::Exclusive))).await.transpose()?;
        let claim = entered(host, holding.as_ref(), self.store.clone(), guest).await?;
        Ok((holding, claim))
    }
}

#[derive(Default)]
pub(super) struct Records {
    pub(super) projects: Vec<(String, Checkout)>,
    pub(super) ports: BTreeSet<NonZero<u16>>,
    unfinished: Vec<PathBuf>,
}

impl Records {
    pub(super) async fn read(home: EngineHome<'_>) -> Result<(Self, Vec<DeploymentError>), DeploymentError> {
        let directories = records(home).await?;
        let (unfinished, folders): (Vec<_>, Vec<_>) = directories.into_iter().partition(|path| path.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with('.')));
        let names = folders.iter().filter_map(|path| path.file_name()?.to_str());
        let reading = names.map(async |project| Ok::<_, DeploymentError>((project.to_owned(), recorded(home, project).await?)));
        let (states, unread): (Vec<_>, _) = join_all(reading).await.into_iter().partition_result();
        let workloads = states.iter().flat_map(|(_, state)| &state.checkout).flat_map(|checkout| checkout.ports.values().chain(checkout.container_ports.values()).copied());
        let ports = workloads.chain(states.iter().flat_map(|(_, state)| state.services.ports().into_values())).collect();
        let projects = states.into_iter().filter_map(|(project, state)| Some((project, state.checkout?))).collect();
        Ok((Self { projects, ports, unfinished }, unread))
    }

    pub(super) async fn engines(&self, home: EngineHome<'_>, selected: Option<(String, Docker)>) -> (BTreeMap<String, Docker>, Vec<DeploymentError>) {
        let held = self.projects.iter().filter_map(|(_, held)| held.docker.as_ref().map(|binding| binding.socket.as_path()));
        let (sockets, unread) = remembered(home).await.unwrap_or_else(|failure| (Vec::new(), vec![failure]));
        let current = selected.as_ref().and_then(|(_, docker)| docker.host().local_socket());
        let elsewhere = held.chain(sockets.iter().map(PathBuf::as_path)).filter(|socket| Some(*socket) != current).collect::<BTreeSet<_>>();
        let reaching = elsewhere.into_iter().map(async |socket| {
            let reached = at_socket(socket).await;
            reached.inspect_err(|failure| tracing::debug!(error = %Report::new(failure), socket = %socket.display(), "the engine of a checkout does not answer")).ok()
        });
        (join_all(reaching).await.into_iter().flatten().chain(selected).collect(), unread)
    }

    pub(super) async fn collect(
        self,
        engines: &BTreeMap<String, Docker>,
        home: EngineHome<'_>,
        now: Timestamp,
        bound: NonZero<usize>,
        stop: &CancellationToken,
    ) -> (Vec<PathBuf>, Vec<DeploymentError>) {
        let unfinished = self.unfinished.into_iter().map(Either::Left);
        let projects = self.projects.into_iter().map(|(name, _)| Either::Right(name));
        let removing = stream::iter(unfinished.chain(projects)).map(async |entry| match entry {
            Either::Left(path) => fs_err::tokio::remove_dir_all(path).await.map(|()| None).map_err(DeploymentError::from),
            Either::Right(name) => retire(engines, home, &Project::new(NAMESPACE, name), now, bound).await,
        });
        let removed = removing.buffer_unordered(bound.get()).take_until(stop.cancelled()).collect::<Vec<_>>().await;
        removed.into_iter().filter_map(Result::transpose).partition_result()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OWNERSHIP]

fn mounted_at(folder: &Path) -> io::Result<Option<OsString>> {
    let device = fs_err::metadata(folder)?.dev();
    let within = folder.ancestors().take_while(|outer| fs_err::metadata(outer).is_ok_and(|held| held.dev() == device));
    Ok(within.last().filter(|top| top.parent().is_some()).map(|top| top.as_os_str().to_owned()))
}

pub(crate) async fn locked(home: EngineHome<'_>, project: &str) -> io::Result<Lock> { Lock::acquire_async(home.path(Location::CheckoutLock { project }), Access::Exclusive).await }

async fn opened(store: &ClaimStore, holding: Option<&Lock>, holder: &Holder) -> Result<Claim, StateFailure> {
    let (local, scope) = (literal!(Name, LOCAL), Scope::everything());
    match (store.open(&local, scope.clone(), holder).await, holding) {
        (Err(StateFailure::Held { .. }), Some(_)) => {
            store.environment(&local).take_over(&scope).await?;
            store.open(&local, scope, holder).await
        }
        (opened, _) => opened,
    }
}

async fn entered(host: &Host, holding: Option<&Lock>, store: ClaimStore, guest: Option<zirbana::local::Docker>) -> Result<Claim, DeploymentError> {
    let root = host.root.clone();
    let disk = task::spawn_blocking(move || mounted_at(&root)).await.map_err(io::Error::from)??;
    let claim = opened(&store, holding, &host.claimant("run the local environment")).await?;
    let registering = claim.update(|state| {
        let folder = host.root.clone().into_os_string();
        state.checkout = Some(match state.checkout.take() {
            Some(earlier) => Checkout { folder, disk, guest: guest.or(earlier.guest), ..earlier },
            None => Checkout { folder, disk, docker: None, guest, ports: BTreeMap::new(), .. },
        });
        state.keep_key(&Snapshot::fresh_key());
        Ok::<_, DeploymentError>(())
    });
    match registering.await {
        Ok(()) => Ok(claim),
        Err(failure) => claim.finish(Err(failure)).await,
    }
}

pub(crate) async fn register(host: &Host, project: &Project) -> Result<(), DeploymentError> {
    let (home, project) = (EngineHome::User(&host.home), project.name.as_str());
    let None = registered(home, project).await? else { return Ok(()) };
    let Some(holding) = Lock::acquire_if_async(home.path(Location::CheckoutLock { project }), Access::Exclusive, Condition::Free).await? else { return Ok(()) };
    let claim = entered(host, Some(&holding), ClaimStore::checkout(home, project), None).await?;
    claim.finish(Ok(())).await
}

pub(super) async fn reclaimed(home: EngineHome<'_>, project: &str, holder: &Holder) -> Result<Option<(Lock, Claim)>, DeploymentError> {
    let Some(_) = registered(home, project).await? else { return Ok(None) };
    let holding = locked(home, project).await?;
    let Some(_) = registered(home, project).await? else { return Ok(None) };
    let claim = opened(&ClaimStore::checkout(home, project), Some(&holding), holder).await?;
    Ok(Some((holding, claim)))
}

pub(crate) async fn registered(home: EngineHome<'_>, project: &str) -> Result<Option<Checkout>, DeploymentError> { Ok(recorded(home, project).await?.checkout) }

pub(super) async fn recorded(home: EngineHome<'_>, project: &str) -> Result<Snapshot, DeploymentError> {
    let reading = ClaimStore::checkout(home, project).read(&literal!(Name, LOCAL)).await;
    reading.map_err(|failure| DeploymentError::from(failure).during(format!("read checkout `{project}`")))
}

// --- [ENGINES]

pub(super) async fn records(home: EngineHome<'_>) -> Result<Vec<PathBuf>, DeploymentError> {
    let held = entries(home.path(Location::Checkouts)).await?;
    Ok(held.into_iter().filter(|(_, metadata)| metadata.is_dir()).map(|(records, _)| records).collect())
}

pub(super) async fn identified(docker: Docker) -> Result<(String, Docker), DockerError> { Ok((sessions::native(&docker).await?, docker)) }

async fn at_socket(socket: &Path) -> Result<(String, Docker), DockerError> { identified(Docker::connect(zirbana_docker::Host::socket(socket))?).await }

pub(crate) async fn rebind(host: &Host, folder: &Path, former: &str, bound: NonZero<usize>) -> Result<Rebound, DeploymentError> {
    let home = EngineHome::User(&host.home);
    let (id, docker) = identified(LocalEngine::find(home)?.connect().await?).await?;
    let current = CheckoutDocker::reached(&docker, Some(&id), folder)?;
    let (records, unread) = Records::read(home).await?;
    unread.into_iter().for_each(|failure| tracing::warn!(error = %Report::new(failure), "the record of a checkout cannot be read"));
    let (engines, unreachable) = records.engines(home, Some((id, docker.clone()))).await;
    DeploymentError::all(unreachable)?;
    let answering = engines.get(former);
    let projects = records.projects.into_iter().filter(|(_, held)| held.folder == *folder).map(|(project, _)| project);
    let rebinding = projects.map(async |project| {
        let Some((_holding, claim)) = reclaimed(home, &project, &host.claimant("rebind")).await? else { return Ok(false) };
        let binding = async {
            let state = claim.state();
            let held = state.checkout.as_ref().filter(|checkout| checkout.folder == *folder).and_then(|held| held.docker.as_ref());
            let Some(held) = held.filter(|held| held.daemon == former) else { return Ok(false) };
            let directory = home.path(Location::Checkout { project: &project });
            give_up(answering.cloned(), held, &Project::new(NAMESPACE, project), folder, directory, bound).await?;
            let recording = claim.update(|next| {
                next.checkout = next.checkout.take().map(|checkout| Checkout { docker: Some(current.clone()), ..checkout });
                Ok::<_, DeploymentError>(())
            });
            recording.await.map(|()| true)
        };
        let outcome = binding.await;
        claim.finish(outcome).await
    });
    let rebound = join_all(rebinding).await.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?;
    rebound.contains(&true).ok_or_else(|| CheckoutError::Unbound { root: folder.to_owned(), engine: former.to_owned() })?;
    Ok(Rebound { folder: folder.to_owned(), former: former.to_owned(), docker: current })
}

async fn give_up(answering: Option<Docker>, former: &CheckoutDocker, project: &Project, root: &Path, records: PathBuf, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let answering = match answering {
        Some(engine) => Ok(Some(engine)),
        None => match at_socket(&former.socket).await {
            Err(unread) if !unread.is_stopped() => Err(DeploymentError::from(unread).during(format!("learn whether Docker engine `{}` still answers at `{}`", former.daemon, former.socket.display()))),
            Ok((daemon, docker)) if daemon == former.daemon => Ok(Some(docker)),
            Ok(_) | Err(_) => Ok(None),
        },
    }?;
    match answering.as_ref() {
        None => Ok(()),
        Some(engine) => {
            let observed = engine.observe_project(project, bound).await?;
            let objects = observed.containers.iter().filter_map(name_of).chain(observed.volumes.iter().map(|volume| volume.name.as_str())).join(", ");
            objects.is_empty().ok_or_else(|| CheckoutError::Held {
                root: root.to_owned(),
                docker: CheckoutDocker::reached(engine, Some(&former.daemon), root).unwrap_or_else(|_| former.clone()),
                objects,
            })?;
            Ok(observed.volumes_complete.ok_or_else(|| CheckoutError::Volumes { root: root.to_owned(), records })?)
        }
    }
}

// --- [REMOVAL]

async fn retire(engines: &BTreeMap<String, Docker>, home: EngineHome<'_>, project: &Project, now: Timestamp, bound: NonZero<usize>) -> Result<Option<PathBuf>, DeploymentError> {
    let Some(holding) = Lock::acquire_if_async(home.path(Location::CheckoutLock { project: &project.name }), Access::Exclusive, Condition::Free).await? else { return Ok(None) };
    let state = recorded(home, &project.name).await?;
    let expiry = state.copy.as_ref().and_then(DataCopy::published).and_then(|copy| copy.expires);
    let Some(checkout) = state.checkout else { return Ok(None) };
    let engine = checkout.docker.as_ref().and_then(|held| engines.get(&held.daemon));
    let root = Path::new(&checkout.folder);
    let incomplete = |source: DeploymentError| source.during(format!("finish Docker cleanup for checkout `{}`. Rerun `zirbana prune`", root.display()));
    let Some(retirement) = checkout.retirement(expiry, now).await? else {
        return OptionFuture::from(engine.map(|docker| discard_unneeded(home, docker, project, &[], bound))).await.transpose().map(|_| None);
    };
    if sessions::members(home, &project.name).await?.is_some() {
        return Ok(None);
    }
    let observed = match engine {
        None => checkout.require(None).map(|()| None)?,
        Some(docker) => Some((docker, docker.observe_project(project, bound).await.map_err(|failures| incomplete(failures.into()))?)),
    };
    services(home).reconcile(&service_prefix(project), &[], bound).await?;
    let records = home.path(Location::Checkout { project: &project.name });
    let cleanup = observed.map(async |(docker, inventory)| {
        let removing = async {
            docker.apply_plan(project, Plan::new(project, &[], &[], &inventory)?, bound).await?;
            discard_unneeded(home, docker, project, &[], bound).await
        };
        removing.await.map_err(incomplete)?;
        inventory.volumes_complete.ok_or_else(|| CheckoutError::Volumes { root: root.to_owned(), records: records.clone() })?;
        match retirement {
            Retirement::Gone => Ok::<_, DeploymentError>(inventory.volumes),
            Retirement::Expired => {
                let removed = join_all(inventory.volumes.iter().map(|volume| docker.remove_observed_volume(volume))).await;
                DeploymentError::all(removed.into_iter().filter_map(Result::err).map(|failure| incomplete(failure.into())))?;
                tracing::warn!(folder = %root.display(), "the copy in this checkout reached its expiry, so its data is removed");
                Ok(Vec::new())
            }
        }
    });
    match OptionFuture::from(cleanup).await.transpose()? {
        Some(volumes) if !volumes.is_empty() => {
            let volumes = volumes.iter().map(|volume| &volume.name).join(" ");
            tracing::warn!(folder = %root.display(), volumes, "the checkout is gone and its volumes remain until `docker volume rm` removes them");
            return Ok(None);
        }
        _ => (),
    }
    let receipts = state.volumes.0.into_values().map(|retained| home.path(Location::Volumes).join(retained.volume));
    let forgotten = receipts.chain([records]).map(|path| (path, Content::Absent)).collect::<Vec<_>>();
    let forgetting = task::spawn_blocking(move || {
        let _holding = holding;
        place(forgotten)
    });
    forgetting.await.map_err(io::Error::from)??;
    Ok(Some(PathBuf::from(checkout.folder)))
}
