use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerSummary, DeviceRequest, Mount};
use futures::future::join_all;
use futures::{StreamExt, stream};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::ProcessReference;
use zirbana::route::Addressed;
use zirbana_docker::containers::{has_ended, is_completed, names};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_state::records::Revision;

use self::process::Launch;
use crate::DeploymentError;
use crate::ownership::{WorkloadLabel, has_same_owner, labelled};
use crate::state::Claim;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod configuration;
pub(crate) mod container;
pub(crate) mod image;
pub(crate) mod process;
pub(crate) mod task;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct AppHost<'run> {
    pub docker: &'run Docker,
    pub daemon: &'run Daemon,
    pub project: &'run Project,
    pub observed: &'run Observation,
    pub document: &'run Document,
    pub environment: Option<&'run Environment>,
    pub bound: NonZero<usize>,
    pub claim: &'run Claim,
}

pub(crate) struct Runtime<'deployment> {
    pub machine: &'deployment Name,
    pub published: Option<NonZero<u16>>,
    pub routes: &'deployment [&'deployment Addressed],
    pub origin: Option<IpAddr>,
    pub devices: &'deployment BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
    pub release: Revision,
    pub mounts: &'deployment BTreeMap<Option<NonZero<usize>>, Vec<Mount>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn launching(seen: Observation, serving: BTreeSet<String>) -> Observation {
    let ended = seen.containers.iter().filter(|held| has_ended(held) && !is_completed(held)).filter_map(|held| held.id.clone()).collect();
    Observation { retain_others: true, network_members: BTreeMap::new(), serving, pending_restart: ended, ..seen }
}

pub(crate) fn application(held: &ContainerSummary) -> Option<Name> {
    ProcessReference::from_hostname(labelled(held.labels.as_ref(), WorkloadLabel::Application)?).ok().map(|process| process.app.name().clone())
}

impl AppHost<'_> {
    pub(crate) async fn finish(self, names: &BTreeSet<Name>, launched: &[&Launch]) -> Result<(), DeploymentError> {
        let Self { docker, project, observed, bound, .. } = self;
        let replacing = launched.iter().filter(|launch| launch.predecessor.is_some()).filter_map(|launch| launch.id.as_deref());
        let handovers = stream::iter(replacing).map(async |id| docker.settle(project, id, Handover::Archive).await);
        let failures = handovers.buffer_unordered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await;
        DeploymentError::all(failures.into_iter().map(DeploymentError::from))?;
        self.retire(launched, observed.listed.iter().filter(|held| application(held).is_some_and(|app| names.contains(&app))), true).await
    }

    pub(crate) async fn withdraw(self, units: &BTreeSet<&str>, is_serving: bool) -> Result<(), DeploymentError> {
        let Self { docker, project, observed, claim, .. } = self;
        let (listed, claim) = (docker.project_containers(project).await?, claim.id().to_string());
        let is_unit = |held: &&ContainerSummary| names(held).any(|name| units.contains(name));
        let made = listed.iter().filter(is_unit).filter(|held| labelled(held.labels.as_ref(), WorkloadLabel::Claim) == Some(&claim)).map(|held| (held, is_serving));
        let found = observed.listed.iter().filter(is_unit).map(|held| (held, false));
        let withdrawn = join_all(
            made.chain(found)
                .filter_map(|(held, leaves)| Some((held.id.as_deref()?, leaves)))
                .map(async |(id, leaves)| if leaves { docker.withdraw(project, id).await } else { docker.settle(project, id, Handover::RollBack).await }),
        );
        DeploymentError::all(withdrawn.await.into_iter().filter_map(Result::err).map(DeploymentError::from))
    }

    pub(crate) async fn retire<'held>(self, launched: &[&Launch], containers: impl IntoIterator<Item = &'held ContainerSummary>, retains: bool) -> Result<(), DeploymentError> {
        let Self { docker, project, bound, .. } = self;
        let wanted = launched.iter().filter(|launch| launch.is_continuous()).map(|launch| launch.name.as_str()).collect::<BTreeSet<_>>();
        let owner = project.labels();
        let is_obsolete = |held: &&ContainerSummary| {
            let labels = held.labels.as_ref();
            labelled(labels, WorkloadLabel::Application).is_some()
                && has_same_owner(labels, Some(&owner))
                && project.runs_currently(held)
                && !names(held).any(|name| wanted.contains(name))
                && !launched.iter().any(|launch| launch.predecessor == held.id)
        };
        let removing = stream::iter(containers.into_iter().filter(is_obsolete)).map(async |held| {
            let id = held.id.as_ref().ok_or_else(|| DockerError::Missing { subject: project.to_string() })?;
            if !retains {
                return Ok(docker.stop_and_remove(id).await?);
            }
            docker.settle(project, id, Handover::Archive).await?;
            match docker.retain(project, id).await {
                Ok(()) | Err(DockerError::Missing { .. }) => Ok::<_, DeploymentError>(()),
                Err(error) => Err(error.into()),
            }
        });
        DeploymentError::all(removing.buffer_unordered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)
    }
}
