use core::fmt;
use std::collections::BTreeMap;
use std::error::Report;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use tokio::task;
use zirbana::literal;
use zirbana::reference::LOCAL;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_filesystem::locks::{Access, Lock, LockFile};
use zirbana_state::{Holder, Scope, StateFailure};
use zirbana_terminal::process::line;

use super::cleanup::reach;
use super::sessions::SessionKey;
use crate::errors::class::Classified;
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

impl CheckoutDocker {
    pub(super) fn reached(docker: &Docker, daemon: String) -> Result<Self, DockerError> {
        let socket = docker.host().local_socket().ok_or_else(|| DockerError::Missing { subject: "local Docker socket".to_owned() })?;
        Ok(Self { daemon, socket: std::path::absolute(socket)? })
    }
}

impl Checkout {
    pub(crate) fn require(&self, daemon: Option<&str>) -> Result<(), DeploymentError> {
        let foreign = self.docker.as_ref().filter(|docker| daemon != Some(docker.daemon.as_str()));
        foreign.map_or(Ok(()), |CheckoutDocker { daemon: expected, socket }| {
            let (observed, rebinding) = (daemon.unwrap_or("no engine that answers"), line([OsStr::new(expected), OsStr::new("--folder"), self.folder.as_os_str()]));
            let reason = format!(
                "uses Docker engine `{expected}`, last reached at `{}`. Found instead: {observed}. \
                Start the engine, or select its socket with DOCKER_HOST. If it was reset or removed, `zirbana rebind {rebinding}` gives up its data",
                socket.display()
            );
            Err(DeploymentError::refused(self.folder.display(), reason))
        })
    }

    pub(crate) fn bound(self, docker: &Docker, daemon: &Daemon) -> Result<Self, DeploymentError> {
        self.require(Some(&daemon.id))?;
        Ok(Self { docker: Some(CheckoutDocker::reached(docker, daemon.id.clone())?), ..self })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENTERING]

async fn open(store: &ClaimStore, holder: &Holder) -> Result<Claim, StateFailure> {
    let (local, scope) = (literal!(Name, LOCAL), Scope::everything());
    match store.open(&local, scope.clone(), holder).await {
        Err(StateFailure::Held { .. }) => {
            store.environment(&local).take_over(&scope).await?;
            store.open(&local, scope, holder).await
        }
        opened => opened,
    }
}

pub(super) async fn enter(store: &ClaimStore, home: EngineHome<'_>, project: &str, holder: &Holder) -> Result<Option<(Lock, Claim)>, DeploymentError> {
    let holding = locked(home, project).await?;
    let Some(_) = recorded(home, project).await?.checkout else { return Ok(None) };
    let claim = open(store, holder).await?;
    Ok(Some((holding, claim)))
}

impl Context<'_> {
    pub(super) async fn occupied<T>(&self, guest: Option<zirbana::local::Docker>, work: impl AsyncFnOnce(&Claimed<'_, Self>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let entering = async || {
            let holding = match SessionKey::of(&self.project) {
                SessionKey::Checkout(checkout) => Some(locked(self.home(), &checkout).await?),
                SessionKey::App(_) | SessionKey::Fixtures => None,
            };
            let root = self.host.root.clone();
            let disk = task::spawn_blocking(move || mounted_at(&root)).await.map_err(io::Error::from)??;
            let claim = open(self.store().await?, &self.host.claimant("run the local environment")).await?;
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

pub(super) fn unlisted(root: &Path, records: &Path) -> DeploymentError {
    let reason = format!("Docker lists its volumes incompletely, so its records remain at `{}`. Repeat the command once the engine lists them all", records.display());
    DeploymentError::reported(FailureClass::Unavailable, format!("`{}`: {reason}", root.display()))
}

pub(crate) async fn rebind(run: &Run, host: &Host, folder: &Path, former: &str) -> Result<Rebound, DeploymentError> {
    let folder = &zirbana_filesystem::existing(fs_err::tokio::canonicalize(folder).await)?.unwrap_or_else(|| folder.components().collect());
    let home = EngineHome::User(&host.home);
    let docker = LocalEngine::find(home)?.connect().await?;
    let current = CheckoutDocker::reached(&docker, docker.daemon_id().await?)?;
    let (records, unread) = Records::read(home).await?;
    unread.into_iter().for_each(|failure| tracing::warn!(error = %failure, "the record of a checkout cannot be read"));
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
                    let held = || {
                        format!(
                            "still has {objects} at Docker engine `{former}`, which answers at `{}`. Select that socket with DOCKER_HOST to keep the data, or remove these objects there first",
                            docker.socket.display()
                        )
                    };
                    objects.is_empty().ok_or_else(|| DeploymentError::refused(folder.display(), held()))?;
                    observed.volumes_complete.ok_or_else(|| unlisted(folder, &home.path(Location::Checkout { project: &project })))?;
                }
                (None, Some(silence)) if !silence.is_stopped() => {
                    let reason = format!("could not learn whether Docker engine `{former}` still answers at `{}`: {}", bound.socket.display(), Report::new(silence));
                    return Err(DeploymentError::reported(silence.class(), reason));
                }
                (None, _) => (),
            }
            let recording = claim.update(|next| next.checkout = next.checkout.take().map(|checkout| Checkout { docker: Some(current.clone()), ..checkout }));
            recording.await?;
            Ok(true)
        };
        let outcome = binding.await;
        claim.finish(outcome).await
    });
    let rebound = join_all(rebinding).await.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?;
    rebound.contains(&true).ok_or_else(|| DeploymentError::refused(folder.display(), format!("has no readable record that binds it to Docker engine `{former}`")))?;
    Ok(Rebound { folder: folder.to_owned(), former: former.to_owned(), docker: current })
}
