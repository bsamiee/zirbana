use core::num::NonZero;
use core::{convert, iter};
use std::collections::BTreeSet;

use bollard::models::ContainerSummary;
use futures::future::join_all;
use oci_spec::image::Digest;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Segment};
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Project};
use zirbana_state::Scope;

use crate::DeploymentError;
use crate::application::copies::open_jobs;
use crate::application::image::discard_unneeded;
use crate::application::{application, is_over};
use crate::host::Run;
use crate::operator::Operator;
use crate::state::retention::{OpenJobs, Retained};
use crate::state::work::workloads::TaskRun;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Host<'run> {
    pub docker: &'run Docker,
    pub project: &'run Project,
    pub machine: &'run Name,
    pub bound: NonZero<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn sweep(run: &Run, operator: &Operator<'_>, engines: Vec<(Name, Docker)>, apps: &BTreeSet<Address>) -> Result<(), DeploymentError> {
    let sweeping = async |claim: &Claim| {
        let state = claim.state();
        let jobs = Box::pin(open_jobs(run, operator, (&state, claim.into()))).await;
        let without = state.without_jobs(&jobs);
        let settling = claim.update(|state| {
            state.settle_jobs(&without, |app| claim.writes(app));
            Ok::<_, DeploymentError>(())
        });
        let settled = settling.await;
        let discarding = engines.into_iter().map(async |(machine, docker)| {
            let docker = claim.fenced(docker);
            let host = Host { docker: &docker, project: &operator.project, machine: &machine, bound: run.parallel };
            host.discard((&state, &jobs), |app| apps.contains(app), convert::identity, (iter::empty(), false)).await.map_err(|error| error.at(Segment::Machine(machine.clone())))
        });
        DeploymentError::all(join_all(discarding).await.into_iter().chain([settled]).filter_map(Result::err))
    };
    Box::pin(operator.claimed(run, Scope::write(apps), "remove what no release needs", sweeping)).await
}

impl Host<'_> {
    pub(super) async fn discard(
        &self,
        (state, jobs): (&Snapshot, &OpenJobs),
        includes: impl Fn(&Address) -> bool,
        renamed: impl Fn(Name) -> Name,
        (current, is_whole): (impl Iterator<Item = Digest>, bool),
    ) -> Result<(), DeploymentError> {
        let Self { docker, project, machine, bound } = *self;
        let retained = state.retained(jobs);
        let staying = retained.iter().flat_map(|release| release.containers(machine)).collect::<BTreeSet<_>>();
        let attempts = state.records.values().filter_map(TaskRun::latest).map(|run| run.id).collect::<BTreeSet<_>>();
        let owns = |container: &ContainerSummary| application(container).is_some_and(|app| includes(&Segment::App(renamed(app)).into()));
        let listed = docker.project_containers(project).await?;
        let stays = |container: &ContainerSummary| names(container).chain(container.id.as_deref()).any(|name| staying.contains(name) || attempts.contains(name));
        let unused = listed.iter().filter(|container| is_over(container) && owns(container) && !stays(container)).filter_map(|container| container.id.as_deref());
        docker.remove_each(project, unused, bound).await?;
        let known = state.images_on(machine).filter(|(owner, _)| includes(&Address::from((*owner).clone()))).map(|(_, digest)| digest.clone()).collect::<Vec<_>>();
        let is_here = |on: &ComputeTarget| on.try_as_machine_ref().is_some_and(|on| on.name() == machine);
        let needed = retained.iter().flat_map(Retained::images).filter(|(on, _)| is_here(on)).map(|(_, digest)| digest.clone()).chain(current).collect::<Vec<_>>();
        discard_unneeded(docker, project, &known, &needed, is_whole, bound).await
    }
}
