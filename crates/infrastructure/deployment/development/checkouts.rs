use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use tokio::task;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL};
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_filesystem::locks::{Access, Lock, LockFile};
use zirbana_state::{Holder, Scope, StateFailure};
use zirbana_terminal::process::line;

use super::cleanup::reach;
use super::sessions::SessionKey;
use crate::host::docker::LocalEngine;
use crate::host::ownership::NAMESPACE;
use crate::host::paths::{EngineHome, Location};
use crate::host::{Host, Run};
use crate::operator::{Claimed, Context};
use crate::state::checkouts::{Checkout, CheckoutDocker, Records, locked, mounted_at, recorded};
use crate::state::{Claim, ClaimStore, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Serialize, derive_more::Display, schemars::JsonSchema)]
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
    #[error("checkout `{}` holds no data that this backend can copy. Run `zirbana up` there first", .root.display())]
    Empty { root: PathBuf },
    #[error("checkout `{}` stores nothing but {}, and a copy leaves volumes out until `--resource` names each", .root.display(), .volumes.iter().format(", "))]
    Unselected { root: PathBuf, volumes: BTreeSet<Address> },
    #[error("a session of checkout `{}` is running. End its `up` and `exec` before you copy data into it", .root.display())]
    InUse { root: PathBuf },
    #[error("checkout `{}` already holds {}. State `--replace` to give up what is there", .root.display(), .resources.iter().format(", "))]
    Occupied { root: PathBuf, resources: BTreeSet<Address> },
    #[error("checkout `{}` also holds {}, which this copy leaves alone. Expiry removes all data of a checkout, so leave out `--expire`", .root.display(), .resources.iter().format(", "))]
    Mixed { root: PathBuf, resources: BTreeSet<Address> },
    #[error("incomplete Docker volume list for `{}`. Records remain at `{}`. Repeat the command once its engine lists them all", .root.display(), .records.display())]
    Volumes { root: PathBuf, records: PathBuf },
}

impl From<CheckoutError> for DeploymentError {
    fn from(error: CheckoutError) -> Self {
        let class = match &error {
            CheckoutError::Volumes { .. } => FailureClass::Unavailable,
            CheckoutError::InUse { .. } => FailureClass::Retry,
            CheckoutError::Daemon { .. }
            | CheckoutError::Empty { .. }
            | CheckoutError::Held { .. }
            | CheckoutError::Mixed { .. }
            | CheckoutError::Occupied { .. }
            | CheckoutError::Unbound { .. }
            | CheckoutError::Unselected { .. } => FailureClass::Refused,
        };
        Self::foreign(class, error)
    }
}

impl CheckoutDocker {
    pub(super) fn reached(docker: &Docker, daemon: String) -> Result<Self, DockerError> {
        let socket = docker.host().local_socket().ok_or_else(|| DockerError::Missing { subject: "local Docker socket".to_owned() })?;
        Ok(Self { daemon, socket: std::path::absolute(socket)? })
    }
}

impl Checkout {
    pub(crate) fn require(&self, daemon: Option<&str>) -> Result<(), CheckoutError> {
        let foreign = self.docker.as_ref().filter(|docker| daemon != Some(docker.daemon.as_str()));
        foreign.map_or(Ok(()), |CheckoutDocker { daemon: expected, socket }| {
            Err(CheckoutError::Daemon { root: PathBuf::from(&self.folder), expected: expected.clone(), socket: socket.clone(), observed: daemon.unwrap_or("no engine that answers").to_owned() })
        })
    }

    pub(crate) fn bound(self, docker: &Docker, daemon: &Daemon) -> Result<Self, DeploymentError> {
        self.require(Some(&daemon.id))?;
        Ok(Self { docker: Some(CheckoutDocker::reached(docker, daemon.id.clone())?), ..self })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENTERING]

async fn open(store: &ClaimStore, holding: Option<&Lock>, holder: &Holder) -> Result<Claim, StateFailure> {
    let (local, scope) = (literal!(Name, LOCAL), Scope::everything());
    match (store.open(&local, scope.clone(), holder).await, holding) {
        (Err(StateFailure::Held { .. }), Some(_)) => {
            store.environment(&local).take_over(&scope).await?;
            store.open(&local, scope, holder).await
        }
        (opened, _) => opened,
    }
}

pub(super) async fn enter(store: &ClaimStore, home: EngineHome<'_>, project: &str, holder: &Holder) -> Result<Option<(Lock, Claim)>, DeploymentError> {
    let holding = locked(home, project).await?;
    let Some(_) = recorded(home, project).await?.checkout else { return Ok(None) };
    let claim = open(store, Some(&holding), holder).await?;
    Ok(Some((holding, claim)))
}

impl Context<'_> {
    pub(super) async fn occupied<T>(&self, guest: Option<zirbana::local::Docker>, work: impl AsyncFnOnce(&Claimed<'_, Self>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let entering = async || {
            let shared = matches!(SessionKey::of(&self.project), SessionKey::Checkout(_)).then(|| locked(self.home(), &self.project.name));
            let holding = OptionFuture::from(shared).await.transpose()?;
            let root = self.host.root.clone();
            let disk = task::spawn_blocking(move || mounted_at(&root)).await.map_err(io::Error::from)??;
            let claim = open(self.store().await?, holding.as_ref(), &self.host.claimant("run the local environment")).await?;
            Ok::<_, DeploymentError>((holding, disk, claim))
        };
        let (_holding, disk, claim) = self.run.bounded(entering).await?;
        let working = async {
            let registering = claim.update(|state| {
                let folder = self.host.root.clone().into_os_string();
                state.checkout = Some(match state.checkout.take() {
                    Some(earlier) => Checkout { folder, disk, guest: guest.or(earlier.guest), ..earlier },
                    None => Checkout { folder, disk, docker: None, guest, ports: BTreeMap::new(), .. },
                });
                state.keep_key(&Snapshot::fresh_key());
                Ok::<_, DeploymentError>(())
            });
            registering.await?;
            work(&Claimed::new(self, &claim)).await
        };
        let worked = Box::pin(working).await;
        claim.finish(worked).await
    }

    pub(super) async fn register(&self) -> Result<(), DeploymentError> {
        let None = recorded(self.home(), &self.project.name).await?.checkout else { return Ok(()) };
        let Some(_) = LockFile::new(self.home().path(Location::CheckoutLock { project: &self.project.name })).try_lock(Access::Exclusive)? else { return Ok(()) };
        self.occupied(None, async |_| Ok(())).await
    }

    pub(super) async fn registered<T>(&self, command: impl fmt::Display, work: impl AsyncFnOnce(&Claimed<'_, Self>) -> Result<T, DeploymentError>) -> Result<Option<T>, DeploymentError> {
        let entering = async || enter(self.store().await?, self.home(), &self.project.name, &self.host.claimant(command)).await;
        let Some((_holding, claim)) = self.run.bounded(entering).await? else { return Ok(None) };
        let worked = self.run.bounded(async || work(&Claimed::new(self, &claim)).await).await;
        claim.finish(worked).await.map(Some)
    }
}

// --- [ENGINES]

pub(crate) async fn rebind(run: &Run, host: &Host, folder: &Path, former: &str) -> Result<Rebound, DeploymentError> {
    let home = EngineHome::User(&host.home);
    let docker = LocalEngine::find(home)?.connect().await?;
    let current = CheckoutDocker::reached(&docker, docker.daemon_id().await?)?;
    let (records, unread) = Records::read(home).await?;
    unread.into_iter().for_each(|failure| tracing::warn!(error = %Report::new(failure), "the record of a checkout cannot be read"));
    let (engines, silent) = reach(home, &records, Some((current.daemon.clone(), docker))).await?;
    let projects = records.projects.into_iter().filter(|(_, checkout)| checkout.folder == *folder && checkout.docker.as_ref().is_some_and(|docker| docker.daemon == former));
    let rebinding = projects.map(async |(project, _)| {
        let Some((_holding, claim)) = enter(&ClaimStore::checkout(home, &project), home, &project, &host.claimant("rebind")).await? else { return Ok(false) };
        let binding = async {
            let state = claim.state();
            let Some(bound) = state.checkout.as_ref().and_then(|checkout| checkout.docker.as_ref()).filter(|docker| docker.daemon == former) else { return Ok(false) };
            match (engines.get(former), silent.get(&bound.socket)) {
                (Some(engine), _) => {
                    let observed = engine.project(&Project::new(NAMESPACE, &project), run.parallel).observe().await?;
                    let objects = observed.containers.iter().map(|container| container.name.as_str()).chain(observed.volumes.iter().map(|volume| volume.name.as_str())).join(", ");
                    let docker = CheckoutDocker::reached(engine, former.to_owned())?;
                    objects.is_empty().ok_or_else(|| CheckoutError::Held { root: folder.to_owned(), docker, objects })?;
                    observed.volumes_complete.ok_or_else(|| CheckoutError::Volumes { root: folder.to_owned(), records: home.path(Location::Checkout { project: &project }) })?;
                }
                (None, Some(silence)) if !silence.is_stopped() => {
                    let reason = format!("could not learn whether Docker engine `{former}` still answers at `{}`: {}", bound.socket.display(), Report::new(silence));
                    return Err(DeploymentError::reported(FailureClass::from(silence), reason));
                }
                (None, _) => (),
            }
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
