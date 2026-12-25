use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerInspectResponse, ContainerSummary, DeviceRequest, RestartPolicyNameEnum};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use zirbana::names::Name;
use zirbana::reference::ProcessReference;
use zirbana_docker::containers::{is_completed, is_running};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{Daemon, Docker, DockerError, Label, Project};
use zirbana_state::records::Revision;

use self::process::Launch;
use crate::DeploymentError;
use crate::ownership::{WorkloadLabel, has_same_owner, labelled};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod configuration;
pub(crate) mod container;
pub(crate) mod image;
pub(crate) mod process;
pub(crate) mod seeds;
pub(crate) mod task;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct AppHost<'run> {
    pub docker: &'run Docker,
    pub daemon: &'run Daemon,
    pub project: &'run Project,
    pub observed: &'run Observation,
    pub bound: NonZero<usize>,
}

pub(crate) struct Runtime<'deployment> {
    pub machine: &'deployment Name,
    pub is_routed: bool,
    pub origin: Option<IpAddr>,
    pub devices: &'deployment BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
    pub release: Revision,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn launching(seen: Observation, serving: BTreeSet<String>) -> Observation {
    let ended = seen.containers.iter().filter(|held| has_ended(held)).filter_map(|held| held.id.clone()).collect();
    Observation { retain_others: true, network_members: BTreeMap::new(), serving, pending_restart: ended, ..seen }
}

fn has_ended(held: &ContainerInspectResponse) -> bool {
    let policy = held.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()?.name);
    let started = held.state.as_ref().and_then(|state| state.started_at.as_deref()).is_some_and(|at| !at.starts_with("0001"));
    matches!(policy, None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY)) && started && !is_running(held) && !is_completed(held)
}

pub(crate) fn application(held: &ContainerSummary) -> Option<Name> {
    ProcessReference::from_hostname(labelled(held.labels.as_ref(), WorkloadLabel::Application)?).ok().map(|process| process.app.name().clone())
}

impl AppHost<'_> {
    pub(crate) async fn finish(self, names: &BTreeSet<Name>, launched: &[&Launch]) -> Result<(), DeploymentError> {
        let Self { docker, project, observed, bound, .. } = self;
        let handovers = stream::iter(launched.iter().filter(|launch| launch.predecessor.is_some())).map(async |launch| docker.settle(project, &launch.name, Handover::Archive).await);
        let failures = handovers.buffer_unordered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await;
        DeploymentError::all(failures.into_iter().map(DeploymentError::from))?;
        self.retire(launched, observed.listed.iter().filter(|held| application(held).is_some_and(|app| names.contains(&app))), true).await
    }

    pub(crate) async fn withdraw(self, names: &[String], is_serving: bool) -> Result<(), DeploymentError> {
        let Self { docker, project, observed, .. } = self;
        let withdrawn = join_all(names.iter().map(async |name| {
            if !docker.predecessors(project, name).await?.is_empty() {
                return docker.settle(project, name, Handover::RollBack).await.map_err(DeploymentError::from);
            }
            let started = docker.container(name).await?.and_then(|held| held.id).filter(|id| is_serving && !observed.listed.iter().any(|held| held.id.as_ref() == Some(id)));
            Ok(OptionFuture::from(started.map(async |id| docker.stop_and_remove(&id).await)).await.transpose().map(drop)?)
        }));
        DeploymentError::all(withdrawn.await.into_iter().filter_map(Result::err))
    }

    pub(crate) async fn retire<'held>(self, launched: &[&Launch], containers: impl IntoIterator<Item = &'held ContainerSummary>, retains: bool) -> Result<(), DeploymentError> {
        let Self { docker, project, bound, .. } = self;
        let wanted = launched.iter().filter(|launch| launch.continuous()).map(|launch| launch.name.as_str()).collect::<BTreeSet<_>>();
        let owner = project.labels();
        let is_obsolete = |held: &&ContainerSummary| {
            let labels = held.labels.as_ref();
            labelled(labels, WorkloadLabel::Application).is_some()
                && has_same_owner(labels, Some(&owner))
                && project.runs_currently(held)
                && !held.names.iter().flatten().any(|name| wanted.contains(name.trim_start_matches('/')))
                && !launched.iter().any(|launch| launch.predecessor == held.id)
        };
        let removing = stream::iter(containers.into_iter().filter(is_obsolete)).map(async |held| {
            let id = held.id.as_ref().ok_or_else(|| DockerError::Missing { subject: project.to_string() })?;
            if !retains {
                return Ok(docker.stop_and_remove(id).await?);
            }
            let name = labelled(held.labels.as_ref(), Label::Name).ok_or_else(|| DockerError::Missing { subject: id.clone() })?;
            docker.settle(project, name, Handover::Archive).await?;
            match docker.retain(project, id).await {
                Ok(()) | Err(DockerError::Missing { .. }) => Ok::<_, DeploymentError>(()),
                Err(error) => Err(error.into()),
            }
        });
        DeploymentError::all(removing.buffer_unordered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)
    }
}

pub(crate) fn fingerprint(value: &impl serde::Serialize) -> Result<String, DeploymentError> { Ok(hex::encode(hmac_sha256::Hash::hash(&serde_jcs::to_vec(value)?))) }
