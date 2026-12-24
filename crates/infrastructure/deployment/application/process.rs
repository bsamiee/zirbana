use core::net::SocketAddr;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use bollard::models::ContainerInspectResponse;
use futures::future::OptionFuture;
use nonempty_collections::{NEVec, nev};
use oci_spec::image::Digest;
use tokio::sync::{OnceCell, Semaphore};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::ProcessReference;
use zirbana_docker::containers::health::probe_image;
use zirbana_docker::containers::ports::bindings;
use zirbana_docker::containers::{id_of, is_completed, is_running, labels};
use zirbana_docker::projects::plan::Change;
use zirbana_docker::projects::replacement::{Failure, Member, Retention};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Label};

use super::LaunchFailure;
use super::container::{ProcessContainer, SITE_FILE, attributed};
use super::task::{exit_message, exit_reason, exited};
use crate::DeploymentError;
use crate::host::paths::{EngineHome, Location};
use crate::ownership::{WorkloadLabel, has_same_owner, labelled};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Launch {
    pub reference: ProcessReference,
    pub replica: Option<NonZero<usize>>,
    pub name: String,
    pub id: Option<String>,
    pub port: Option<NonZero<u16>>,
    pub image: Digest,
    pub predecessor: Option<String>,
    outcome: Outcome,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum Outcome {
    Ready { endpoint: Option<SocketAddr> },
    Completed,
}

impl Launch {
    #[must_use]
    pub const fn continuous(&self) -> bool { matches!(self.outcome, Outcome::Ready { .. }) }

    #[must_use]
    pub const fn endpoint(&self) -> Option<SocketAddr> {
        match self.outcome {
            Outcome::Ready { endpoint } => endpoint,
            Outcome::Completed => None,
        }
    }
}

impl core::fmt::Display for Launch {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let Self { reference, replica, image, outcome, .. } = self;
        write!(out, "{reference}")?;
        replica.iter().try_for_each(|replica| write!(out, " replica {replica}"))?;
        match outcome {
            Outcome::Ready { endpoint: Some(endpoint) } => write!(out, " ready at {endpoint} ({image})"),
            Outcome::Ready { endpoint: None } => write!(out, " ready ({image})"),
            Outcome::Completed => write!(out, " completed ({image})"),
        }
    }
}

pub(super) struct Launcher<'launch> {
    pub(super) docker: &'launch Docker,
    pub(super) home: &'launch Path,
    pub(super) probe: OnceCell<()>,
    pub(super) starting: Semaphore,
    pub(super) desired: BTreeSet<String>,
    pub(super) protected: Option<&'launch BTreeSet<String>>,
    pub(super) retains_previous: bool,
}

impl Launcher<'_> {
    pub(super) async fn launch(&self, process: ProcessContainer) -> Result<Launch, DeploymentError> {
        let docker = self.docker;
        let receipt = process.once.then(|| completion(self.home, &process.spec)).transpose()?;
        if is_recorded(receipt.as_ref()).await? {
            return Ok(launch(process, None, None, Outcome::Completed));
        }
        let (project, name) = (&process.spec.project, process.spec.name.as_str());
        docker.recover_replacements(project, Some(name)).await?;
        let mut activated = None;
        let settled = async {
            let (id, fresh) = self.place(&process, &mut activated).await?;
            let outcome = if process.once { self.complete(&process, &id, fresh, receipt).await? } else { self.serve(&process, &id, fresh).await? };
            Ok((outcome, id))
        };
        match Box::pin(settled).await {
            Ok((outcome, id)) => {
                let predecessor = if self.retains_previous { docker.predecessors(project, name).await?.into_iter().next() } else { docker.complete_handover(project, name).await.map(|()| None)? };
                Ok(launch(process, Some(id), predecessor, outcome))
            }
            Err(failure) => {
                let undone = OptionFuture::from(activated.map(|candidate| Box::pin(self.withdraw(&process, candidate)))).await.transpose();
                Err(unrecovered(&process.reference, failure, undone.map(drop)))
            }
        }
    }

    async fn place(&self, process: &ProcessContainer, activated: &mut Option<String>) -> Result<(String, bool), DeploymentError> {
        let (docker, ProcessContainer { reference, volumes, spec, revision, instrumented, .. }) = (self.docker, process);
        let (project, name) = (&spec.project, spec.name.as_str());
        let mut preparing = Some(self.starting.acquire().await.map_err(std::io::Error::other)?);
        if spec.probe.runs_in_helper() {
            self.probe.get_or_try_init(async || docker.acquire(&probe_image()?, None).await.map(drop)).await?;
        }
        let observe = async || {
            let held = docker.container(name).await?;
            let change = OptionFuture::from(held.as_ref().map(|held| reusable(docker, process, held))).await.transpose()?.flatten();
            Ok::<_, DockerError>((held, change))
        };
        let (mut held, mut change) = observe().await?;
        if change.is_none() {
            let predecessors = docker.predecessors(project, name).await?;
            if !predecessors.is_empty() {
                let protected = |id: &str| self.protected.is_some_and(|ids| ids.contains(id));
                match (self.retains_previous, held.as_ref().and_then(|held| held.id.as_deref()).is_some_and(protected)) {
                    (true, true) if predecessors.iter().any(|id| protected(id)) =>
                        return Err(DeploymentError::Destination { name: name.to_owned(), reason: "ingress still needs both the running container and its predecessor".to_owned() }),
                    (true, true) => docker.archive_handover(project, name).await?,
                    (false, _) if held.as_ref().is_some_and(|held| is_running(held) || is_completed(held)) => docker.complete_handover(project, name).await?,
                    _ => {
                        docker.roll_back_handover(project, name).await?;
                        (held, change) = observe().await?;
                    }
                }
            }
        }
        if let (Some(held), Some(change)) = (&held, change) {
            let started = matches!(change, Change::Start { .. } | Change::Probe { .. });
            Box::pin(docker.apply_change(project, change, Retention::Remove)).await?;
            return Ok((id_of(held)?.to_owned(), started));
        }
        for volume in volumes {
            docker.ensure_volume(&project.namespace, volume.clone()).await?;
        }
        let predecessor = match held {
            Some(held) => Some(id_of(&held)?.to_owned()),
            None => self.port_holder(spec, reference.app.name()).await?,
        };
        let prepare = async |member: &ContainerSpec, created: &str| -> Result<(), DeploymentError> {
            let served = OptionFuture::from((!member.uploads.is_empty()).then(|| docker.file_status(created, SITE_FILE))).await.transpose()?.flatten();
            served
                .is_none()
                .ok_or_else(|| DeploymentError::AppOption { app: reference.app.name().clone(), reason: format!("already serves its own {SITE_FILE}, which supplies the app's public settings") })
        };
        let ready = async |member: &ContainerSpec, candidate: &str| {
            drop(preparing.take());
            let failure = docker.wait_ready(member, candidate).await.err();
            available((docker, reference, name, candidate), failure).await.map(drop)
        };
        let launch = revision.map_or(Cow::Borrowed(spec.as_ref()), |revision| Cow::Owned(attributed(spec, revision, *instrumented)));
        let replaced = Box::pin(docker.replace(project, name, nev![Member { spec: &launch, predecessor }], Retention::Keep, prepare, ready)).await;
        let containers = replaced.map_err(|Failure { cause, recovery }| unrecovered(reference, cause, recovery.map_err(DeploymentError::from)))?;
        let candidate = containers.into_iter().next().ok_or_else(|| missing(name))?;
        *activated = Some(candidate.clone());
        Ok((candidate, true))
    }

    async fn complete(&self, process: &ProcessContainer, id: &str, fresh: bool, receipt: Option<(PathBuf, String)>) -> Result<Outcome, DeploymentError> {
        if fresh {
            self.docker.api().start_container(id, None).await.map_err(DockerError::from)?;
        }
        let exit = self.docker.wait_exit(id, None).await?;
        let status = exit.status;
        let message = exit_message(self.docker, id, exit).await;
        if status != 0 || message.is_some() {
            return Err(exited((self.docker, &process.reference, &process.spec.name, id), status, message.unwrap_or_default()).await.into());
        }
        if let Some((file, key)) = receipt {
            tokio::task::spawn_blocking(move || zirbana_filesystem::replace(&file, 0o600, key.as_bytes())).await.map_err(std::io::Error::from)??;
        }
        Ok(Outcome::Completed)
    }

    async fn serve(&self, ProcessContainer { reference, spec, port, .. }: &ProcessContainer, id: &str, fresh: bool) -> Result<Outcome, DeploymentError> {
        let readiness = if fresh { None } else { self.docker.wait_ready(spec, id).await.err() };
        let actual = available((self.docker, reference, &spec.name, id), readiness).await?;
        let endpoint = port.map(|target| {
            let ports = actual.network_settings.as_ref().and_then(|network| network.ports.as_ref());
            let key = format!("{target}/tcp");
            bindings(ports)
                .find_map(|(inside, address, outside)| Some(SocketAddr::new(address.filter(|address| inside == key && address.is_loopback())?, outside?.get())))
                .ok_or_else(|| missing(&spec.name))
        });
        Ok(Outcome::Ready { endpoint: endpoint.transpose()? })
    }

    async fn port_holder(&self, spec: &ContainerSpec, application: &Name) -> Result<Option<String>, DockerError> {
        let fixed = bindings(spec.body.host_config.as_ref().and_then(|host| host.port_bindings.as_ref())).filter_map(|(_, _, port)| port).collect::<BTreeSet<_>>();
        if fixed.is_empty() {
            return Ok(None);
        }
        let project = &spec.project;
        let owner = project.labels();
        Ok(self.docker.project_containers(project).await?.into_iter().find_map(|held| {
            let labels = held.labels.as_ref();
            let same = labelled(labels, WorkloadLabel::Application).and_then(|address| address.split_once('.')).is_some_and(|(app, _)| app == application.as_ref());
            let publishes = held.ports.iter().flatten().filter_map(|port| NonZero::new(port.public_port?)).any(|port| fixed.contains(&port));
            let desired = held.names.iter().flatten().any(|name| self.desired.contains(name.trim_start_matches('/')));
            (same && publishes && !desired && project.runs_currently(&held) && has_same_owner(labels, Some(&owner))).then_some(held.id).flatten()
        }))
    }

    async fn withdraw(&self, ProcessContainer { spec, once, .. }: &ProcessContainer, candidate: String) -> Result<(), DeploymentError> {
        let (docker, project) = (self.docker, &spec.project);
        let held = docker.container(&candidate).await?;
        if *once && held.is_some_and(|held| is_running(&held) || is_completed(&held)) {
            return Ok(());
        }
        match docker.predecessors(project, &spec.name).await?.as_slice() {
            [] => Ok(docker.stop_and_remove(&candidate).await?),
            _ => Ok(docker.roll_back_handover(project, &spec.name).await?),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn launch(process: ProcessContainer, id: Option<String>, predecessor: Option<String>, outcome: Outcome) -> Launch {
    let ProcessContainer { reference, replica, spec, port, .. } = process;
    let ContainerSpec { name, image, .. } = *spec;
    Launch { reference, replica, name, id, port, image: image.digest, predecessor, outcome }
}

fn missing(name: &str) -> DockerError { DockerError::Missing { subject: name.to_owned() } }

async fn reusable(docker: &Docker, ProcessContainer { spec, once, revision, instrumented, .. }: &ProcessContainer, held: &ContainerInspectResponse) -> Result<Option<Change>, DockerError> {
    let revision = revision.and_then(|_| labelled(labels(held), WorkloadLabel::Release)?.parse::<Uuid>().ok());
    let comparable = revision.map_or(Cow::Borrowed(&**spec), |revision| Cow::Owned(attributed(spec, revision, *instrumented)));
    if *once {
        let same = comparable.differences(held)?.is_empty() && (is_running(held) || is_completed(held));
        return Ok(same.then(|| Change::Unchanged { name: spec.name.clone() }));
    }
    Ok(Some(docker.plan_container(&comparable, held).await?).filter(|change| !matches!(change, Change::Recreate { .. })))
}

fn completion(home: &Path, spec: &ContainerSpec) -> Result<(PathBuf, String), DeploymentError> {
    let labels = spec.labels()?;
    let configuration = [Label::ConfigHash, Label::Uploads].map(|label| labelled(Some(&labels), label));
    let key = super::fingerprint(&(&spec.name, configuration))?;
    Ok((EngineHome::User(home).path(Location::Completion { container: &key }), key))
}

async fn is_recorded(receipt: Option<&(PathBuf, String)>) -> std::io::Result<bool> {
    let Some((file, key)) = receipt else { return Ok(false) };
    match fs_err::tokio::read_to_string(file).await {
        Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(false),
        held => Ok(held? == *key),
    }
}

fn unrecovered(reference: &ProcessReference, failure: DeploymentError, recovery: Result<(), DeploymentError>) -> DeploymentError {
    let failed = |source| LaunchFailure { app: reference.app.name().clone(), source: Box::new(source) };
    match recovery {
        Ok(()) => failure,
        Err(recovery) => DeploymentError::Applications(nev![failed(failure), failed(recovery)]),
    }
}

async fn available(container: (&Docker, &ProcessReference, &str, &str), failure: Option<NEVec<DockerError>>) -> Result<ContainerInspectResponse, DeploymentError> {
    let (docker, _, name, id) = container;
    let observed = docker.container(id).await?;
    let state = observed.as_ref().and_then(|held| held.state.as_ref());
    let paused = state.is_some_and(|state| state.paused == Some(true));
    match (observed.as_ref().is_some_and(is_running), failure, state.and_then(|state| state.exit_code)) {
        (true, None, _) => observed.ok_or_else(|| missing(name).into()),
        (true, Some(failure), _) => Err(failure.into()),
        (false, Some(failure), _) if paused => Err(failure.into()),
        (false, _, Some(status)) => Err(exited(container, status, state.and_then(exit_reason).unwrap_or_default()).await.into()),
        (false, failure, None) => Err(failure.map_or_else(|| missing(name).into(), DeploymentError::from)),
    }
}
