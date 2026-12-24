use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerInspectResponse, ContainerSummary, RestartPolicyNameEnum};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use nonempty_collections::NEVec;
use zirbana::names::Name;
use zirbana::reference::ProcessReference;
use zirbana_docker::containers::{is_completed, is_running};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{Docker, DockerError, Project};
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

pub(crate) struct Runtime<'deployment> {
    pub is_routed: bool,
    pub origin: Option<IpAddr>,
    pub devices: &'deployment BTreeMap<(ProcessReference, NonZero<usize>), bollard::models::DeviceRequest>,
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

pub(crate) async fn finish((docker, project): (&Docker, &Project), names: &BTreeSet<Name>, launched: &[&Launch], observed: &Observation, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let handovers = stream::iter(launched.iter().filter(|launch| launch.predecessor.is_some())).map(async |launch| docker.settle(project, &launch.name, Handover::Archive).await);
    let failures = handovers.buffer_unordered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await;
    DeploymentError::all(failures.into_iter().map(DeploymentError::from))?;
    let running = observed.listed.iter().filter(|held| application(held).is_some_and(|app| names.contains(&app)));
    retire(docker, project, launched, running, true, bound).await
}

pub(crate) async fn withdraw((docker, project): (&Docker, &Project), names: &[String], (observed, is_serving): (&Observation, bool)) -> Result<(), DeploymentError> {
    let withdrawn = join_all(names.iter().map(async |name| {
        if !docker.predecessors(project, name).await?.is_empty() {
            return docker.settle(project, name, Handover::RollBack).await.map_err(DeploymentError::from);
        }
        let started = docker.container(name).await?.and_then(|held| held.id).filter(|id| is_serving && !observed.listed.iter().any(|held| held.id.as_ref() == Some(id)));
        Ok(OptionFuture::from(started.map(async |id| docker.stop_and_remove(&id).await)).await.transpose().map(drop)?)
    }));
    DeploymentError::all(withdrawn.await.into_iter().filter_map(Result::err))
}

pub(crate) fn application(held: &ContainerSummary) -> Option<Name> {
    ProcessReference::from_hostname(labelled(held.labels.as_ref(), WorkloadLabel::Application)?).ok().map(|process| process.app.name().clone())
}

pub(crate) async fn retire<'held>(
    docker: &Docker,
    project: &Project,
    launched: &[&Launch],
    containers: impl IntoIterator<Item = &'held ContainerSummary>,
    retain: bool,
    bound: NonZero<usize>,
) -> Result<(), DeploymentError> {
    let wanted = launched.iter().filter(|launch| launch.continuous()).map(|launch| launch.name.as_str()).collect::<BTreeSet<_>>();
    let owner = project.labels();
    let obsolete = containers.into_iter().filter(|held| {
        let labels = held.labels.as_ref();
        labelled(labels, WorkloadLabel::Application).is_some()
            && has_same_owner(labels, Some(&owner))
            && project.runs_currently(held)
            && !held.names.iter().flatten().any(|name| wanted.contains(name.trim_start_matches('/')))
            && !launched.iter().any(|launch| launch.predecessor == held.id)
    });
    let removed = stream::iter(obsolete)
        .map(async |held| {
            let id = held.id.as_ref().ok_or_else(|| DockerError::Missing { subject: project.to_string() })?;
            if retain {
                let name = labelled(held.labels.as_ref(), zirbana_docker::Label::Name).ok_or_else(|| DockerError::Missing { subject: id.clone() })?;
                docker.settle(project, name, Handover::Archive).await?;
                match docker.retain(project, id).await {
                    Ok(()) | Err(DockerError::Missing { .. }) => Ok::<_, NEVec<DockerError>>(()),
                    Err(error) => Err(error.into()),
                }
            } else {
                Ok(docker.stop_and_remove(id).await?)
            }
        })
        .buffer_unordered(bound.get())
        .filter_map(async |result| result.err())
        .collect::<Vec<_>>()
        .await;
    NEVec::try_from_vec(removed.into_iter().flatten().collect()).map_or(Ok(()), |failures: NEVec<DockerError>| Err(failures.into()))
}

pub(crate) fn fingerprint(value: &impl serde::Serialize) -> Result<String, DeploymentError> { Ok(hex::encode(hmac_sha256::Hash::hash(&serde_jcs::to_vec(value)?))) }
