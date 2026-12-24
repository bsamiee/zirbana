use core::net::SocketAddr;
use core::num::NonZero;
use core::slice;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use bollard::models::ContainerStateStatusEnum;
use futures::future::OptionFuture;
use oci_spec::image::Digest;
use zirbana::names::Name;
use zirbana::reference::ProcessReference;
use zirbana_docker::containers::exec::Exit;
use zirbana_docker::containers::ports::bindings;
use zirbana_docker::containers::{is_completed, is_running};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan, Resource};
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Label};

use super::container::ProcessContainer;
use super::task::exited;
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
    pub(super) observed: &'launch Observation,
    pub(super) desired: &'launch BTreeSet<String>,
}

impl Launcher<'_> {
    pub(super) async fn launch(&self, mut process: ProcessContainer) -> Result<Launch, DeploymentError> {
        const BOUND: NonZero<usize> = NonZero::new(4).unwrap();
        let docker = self.docker;
        let receipt = process.once.then(|| completion(self.home, &process.spec)).transpose()?;
        if is_recorded(receipt.as_ref()).await? {
            return Ok(launch(process, None, None, Outcome::Completed));
        }
        process.spec.replaces = self.port_holder(&process.spec, process.reference.app.name());
        let (project, name) = (&process.spec.project, process.spec.name.as_str());
        let plan = Plan::new(project, slice::from_ref(&*process.spec), &[], self.observed)?;
        let installs = plan.steps.iter().any(|step| matches!(step.change, Change::Install(_)));
        let settled = async {
            let applied = docker.apply_plan(project, plan, BOUND).await?;
            let id = applied.get(&Resource::Container(name.to_owned())).cloned().ok_or_else(|| missing(name))?;
            let outcome = if process.once { self.complete(&process, &id, receipt).await? } else { self.serve(&process, &id, installs).await? };
            Ok((outcome, id))
        };
        match Box::pin(settled).await {
            Ok((outcome, id)) => {
                let predecessors = OptionFuture::from((installs || !self.observed.replacing(project).is_empty()).then(|| docker.predecessors(project, name))).await;
                let predecessor = predecessors.transpose()?.and_then(|held| held.into_iter().next());
                Ok(launch(process, Some(id), predecessor, outcome))
            }
            Err(failure) => {
                let undone = OptionFuture::from(installs.then(|| Box::pin(self.withdraw(&process)))).await.transpose();
                DeploymentError::cleaned(Err(failure), undone.map(drop))
            }
        }
    }

    async fn complete(&self, process: &ProcessContainer, id: &str, receipt: Option<(PathBuf, String)>) -> Result<Outcome, DeploymentError> {
        let state = self.docker.container(id).await?.and_then(|held| held.state?.status);
        if state == Some(ContainerStateStatusEnum::CREATED) {
            self.docker.api().start_container(id, None).await.map_err(DockerError::from)?;
        }
        let exit = self.docker.wait_exit(id, None).await?;
        if exit != (Exit { status: 0, cause: None }) {
            return Err(exited((self.docker, &process.reference, &process.spec.name, id), exit).await.into());
        }
        if let Some((file, key)) = receipt {
            tokio::task::spawn_blocking(move || zirbana_filesystem::replace(&file, 0o600, key.as_bytes())).await.map_err(std::io::Error::from)??;
        }
        Ok(Outcome::Completed)
    }

    async fn serve(&self, ProcessContainer { spec, port, .. }: &ProcessContainer, id: &str, installed: bool) -> Result<Outcome, DeploymentError> {
        let standing = self.observed.containers.iter().find(|held| !installed && held.id.as_deref() == Some(id) && is_running(held));
        let actual = match standing {
            Some(held) => Cow::Borrowed(held),
            None => Cow::Owned(self.docker.container(id).await?.ok_or_else(|| missing(&spec.name))?),
        };
        let endpoint = port.map(|target| {
            let ports = actual.network_settings.as_ref().and_then(|network| network.ports.as_ref());
            let key = format!("{target}/tcp");
            bindings(ports)
                .find_map(|(inside, address, outside)| Some(SocketAddr::new(address.filter(|address| inside == key && address.is_loopback())?, outside?.get())))
                .ok_or_else(|| missing(&spec.name))
        });
        Ok(Outcome::Ready { endpoint: endpoint.transpose()? })
    }

    fn port_holder(&self, spec: &ContainerSpec, application: &Name) -> Option<String> {
        let fixed = bindings(spec.body.host_config.as_ref().and_then(|host| host.port_bindings.as_ref())).filter_map(|(_, _, port)| port).collect::<BTreeSet<_>>();
        let owner = spec.project.labels();
        self.observed.listed.iter().find_map(|held| {
            let labels = held.labels.as_ref();
            let same = labelled(labels, WorkloadLabel::Application).and_then(|address| address.split_once('.')).is_some_and(|(app, _)| app == application.as_ref());
            let publishes = held.ports.iter().flatten().filter_map(|port| NonZero::new(port.public_port?)).any(|port| fixed.contains(&port));
            let desired = held.names.iter().flatten().any(|name| self.desired.contains(name.trim_start_matches('/')));
            (same && publishes && !desired && spec.project.runs_currently(held) && has_same_owner(labels, Some(&owner))).then(|| held.id.clone()).flatten()
        })
    }

    async fn withdraw(&self, ProcessContainer { spec, once, .. }: &ProcessContainer) -> Result<(), DeploymentError> {
        let (docker, project) = (self.docker, &spec.project);
        match docker.predecessors(project, &spec.name).await?.as_slice() {
            [] => {
                let created = docker.container(&spec.name).await?.filter(|held| !self.observed.containers.iter().any(|known| known.id == held.id));
                let leaves = created.filter(|held| !(*once && (is_running(held) || is_completed(held))));
                Ok(OptionFuture::from(leaves.map(|_| docker.stop_and_remove(&spec.name))).await.transpose().map(drop)?)
            }
            _ => Ok(docker.settle(project, &spec.name, Handover::RollBack).await?),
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
