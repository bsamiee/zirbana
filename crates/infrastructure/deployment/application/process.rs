use core::net::SocketAddr;
use core::num::NonZero;
use core::slice;
use std::borrow::Cow;
use std::collections::BTreeSet;

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use oci_spec::image::Digest;
use zirbana::app::App;
use zirbana::names::Name;
use zirbana::reference::ProcessReference;
use zirbana_docker::containers::is_running;
use zirbana_docker::containers::ports::bindings;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan, Resource};
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{ContainerSpec, Daemon, Docker, DockerError, Project};

use super::configuration::Configuration;
use super::container::{Mode, ProcessContainer, ProcessSettings};
use super::image::Runnable;
use crate::DeploymentError;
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
    pub(crate) const fn completed(reference: ProcessReference, name: String, image: Digest) -> Self {
        Self { reference, replica: None, name, id: None, port: None, image, predecessor: None, outcome: Outcome::Completed }
    }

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

pub(crate) struct Launcher<'launch> {
    pub(crate) docker: &'launch Docker,
    pub(crate) observed: &'launch Observation,
    pub(crate) desired: &'launch BTreeSet<String>,
}

impl Launcher<'_> {
    pub(crate) async fn replicas(
        &self,
        target: (&Project, &Daemon),
        (app, name, replicas, mode): (&App, &Name, &[Option<NonZero<usize>>], Mode<'_>),
        (image, configuration): (&Runnable, &Configuration),
    ) -> Result<(Vec<Launch>, Vec<DeploymentError>), DeploymentError> {
        let (name, row) = app.processes().find(|(held, _)| *held == name).ok_or_else(|| missing(name.as_ref()))?;
        let containers = replicas.iter().map(|&replica| {
            let settings = ProcessSettings::new(app, (name, row))?;
            ProcessContainer::new(target, app, (name, row, settings), (mode, replica, replicas.len()), image, configuration)
        });
        let containers = containers.collect::<Result<Vec<_>, _>>()?;
        Ok(join_all(containers.into_iter().map(|process| Box::pin(self.launch(process)))).await.into_iter().partition_result())
    }

    async fn launch(&self, mut process: ProcessContainer) -> Result<Launch, DeploymentError> {
        const BOUND: NonZero<usize> = NonZero::new(4).unwrap();
        let docker = self.docker;
        process.spec.replaces = self.port_holder(&process.spec, process.reference.app.name());
        let (project, name) = (&process.spec.project, process.spec.name.as_str());
        let plan = Plan::new(project, slice::from_ref(&*process.spec), &[], self.observed)?;
        let installs = plan.steps.iter().any(|step| matches!(step.change, Change::Install(_)));
        let settled = async {
            let applied = docker.apply_plan(project, plan, BOUND).await?;
            let id = applied.get(&Resource::Container(name.to_owned())).cloned().ok_or_else(|| missing(name))?;
            Ok((self.serve(&process, &id, installs).await?, id))
        };
        match Box::pin(settled).await {
            Ok((outcome, id)) => {
                let predecessors = OptionFuture::from((installs || !self.observed.replacing(project).is_empty()).then(|| docker.predecessors(project, name))).await;
                let predecessor = predecessors.transpose()?.and_then(|held| held.into_iter().next());
                let ProcessContainer { reference, replica, spec, port } = process;
                Ok(Launch { reference, replica, name: spec.name, id: Some(id), port, image: spec.image.digest, predecessor, outcome })
            }
            Err(failure) => {
                let undone = OptionFuture::from(installs.then(|| Box::pin(self.withdraw(&process.spec)))).await.transpose();
                DeploymentError::cleaned(Err(failure), undone.map(drop))
            }
        }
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

    async fn withdraw(&self, spec: &ContainerSpec) -> Result<(), DeploymentError> {
        let (docker, project) = (self.docker, &spec.project);
        match docker.predecessors(project, &spec.name).await?.as_slice() {
            [] => {
                let created = docker.container(&spec.name).await?.filter(|held| !self.observed.containers.iter().any(|known| known.id == held.id));
                Ok(OptionFuture::from(created.map(|_| docker.stop_and_remove(&spec.name))).await.transpose().map(drop)?)
            }
            _ => Ok(docker.settle(project, &spec.name, Handover::RollBack).await?),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn missing(name: &str) -> DockerError { DockerError::Missing { subject: name.to_owned() } }
