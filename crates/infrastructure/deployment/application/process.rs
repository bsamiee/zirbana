use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::slice;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerSummary;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use oci_spec::image::Digest;
use zirbana::app::App;
use zirbana::reference::ProcessReference;
use zirbana_docker::containers::{is_running, names, ports};
use zirbana_docker::projects::plan::{Change, Plan, Resource};
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{ContainerSpec, DockerError};

use super::container::{ProcessContainer, Workload};
use super::{AppHost, application};
use crate::DeploymentError;
use crate::ownership::has_same_owner;
use crate::release::Mounted;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Launch {
    pub reference: ProcessReference,
    pub replica: Option<NonZero<usize>>,
    pub name: String,
    pub id: Option<String>,
    pub port: Option<NonZero<u16>>,
    pub image: Digest,
    pub predecessor: Option<String>,
    #[serde(skip)]
    pub(crate) volumes: BTreeMap<String, Mounted>,
    outcome: Outcome,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum Outcome {
    Ready { endpoint: Option<SocketAddr> },
    Completed,
}

impl Launch {
    pub(crate) const fn completed(reference: ProcessReference, name: String, image: Digest) -> Self {
        Self { reference, replica: None, name, id: None, port: None, image, predecessor: None, volumes: BTreeMap::new(), outcome: Outcome::Completed }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl AppHost<'_> {
    pub(crate) async fn launch(self, workload: &Workload<'_>, replicas: &[Option<NonZero<usize>>], desired: &BTreeSet<String>) -> Result<(Vec<Launch>, Vec<DeploymentError>), DeploymentError> {
        let containers = replicas.iter().map(|&replica| workload.container(self, replica, replicas.len())).collect::<Result<Vec<_>, _>>()?;
        let launching = containers.into_iter().map(|process| {
            let former = process.former.clone().filter(|former| self.observed.containers.iter().any(|held| held.id.as_ref() == Some(former)));
            let replaces = former.or_else(|| self.port_holder(&process.spec, workload.app, desired));
            Box::pin(self.replace(ProcessContainer { spec: Box::new(ContainerSpec { replaces, ..*process.spec }), ..process }))
        });
        Ok(join_all(launching).await.into_iter().partition_result())
    }

    async fn replace(self, ProcessContainer { reference, replica, spec, port, volumes, .. }: ProcessContainer) -> Result<Launch, DeploymentError> {
        let Self { docker, project, observed, bound, .. } = self;
        let name = spec.name.as_str();
        let plan = Plan::new(project, slice::from_ref(&*spec), &[], observed)?;
        let installs = plan.steps.iter().any(|step| matches!(step.change, Change::Install(_)));
        let settled = async {
            let applied = docker.apply_plan(project, plan, bound).await?;
            let id = applied.get(&Resource::Container(name.to_owned())).cloned().ok_or_else(|| missing(name))?;
            let endpoint = OptionFuture::from(port.map(|target| self.endpoint(name, &id, target, installs))).await.transpose()?;
            Ok((Outcome::Ready { endpoint }, id))
        };
        match Box::pin(settled).await {
            Ok((outcome, id)) => {
                let predecessors = OptionFuture::from((installs || !observed.replacing(project).is_empty()).then(|| docker.predecessors(project, name))).await;
                let predecessor = predecessors.transpose()?.and_then(|held| held.into_iter().next());
                Ok(Launch { reference, replica, name: spec.name, id: Some(id), port, image: spec.image.digest, predecessor, volumes, outcome })
            }
            Err(failure) => {
                let undone = OptionFuture::from(installs.then(|| Box::pin(self.undo(name)))).await.transpose();
                DeploymentError::cleaned(Err(failure), undone.map(drop))
            }
        }
    }

    async fn endpoint(self, name: &str, id: &str, target: NonZero<u16>, installed: bool) -> Result<SocketAddr, DeploymentError> {
        let standing = self.observed.containers.iter().find(|held| !installed && held.id.as_deref() == Some(id) && is_running(held));
        let actual = match standing {
            Some(held) => Cow::Borrowed(held),
            None => Cow::Owned(self.docker.container(id).await?.ok_or_else(|| missing(name))?),
        };
        Ok(ports::endpoint(&actual, target, IpAddr::is_loopback).ok_or_else(|| missing(name))?)
    }

    fn port_holder(self, spec: &ContainerSpec, app: &App, desired: &BTreeSet<String>) -> Option<String> {
        let fixed = ports::requested(spec.body.host_config.as_ref()).filter_map(|published| published.port).collect::<BTreeSet<_>>();
        let owner = spec.project.labels();
        let is_holder = |held: &&ContainerSummary| {
            application(held).is_some_and(|running| app.names().any(|name| *name == running))
                && held.ports.iter().flatten().filter_map(|port| NonZero::new(port.public_port?)).any(|port| fixed.contains(&port))
                && !names(held).any(|name| desired.contains(name))
                && spec.project.runs_currently(held)
                && has_same_owner(held.labels.as_ref(), Some(&owner))
        };
        self.observed.listed.iter().filter(is_holder).find_map(|held| held.id.clone())
    }

    async fn undo(self, name: &str) -> Result<(), DeploymentError> {
        let Self { docker, project, observed, .. } = self;
        if !docker.predecessors(project, name).await?.is_empty() {
            return Ok(docker.settle(project, name, Handover::RollBack).await?);
        }
        let created = docker.container(name).await?.filter(|held| !observed.containers.iter().any(|known| known.id == held.id));
        Ok(OptionFuture::from(created.map(|_| docker.stop_and_remove(name))).await.transpose().map(drop)?)
    }
}

fn missing(name: &str) -> DockerError { DockerError::Missing { subject: name.to_owned() } }
