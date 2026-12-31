use core::future::ready;
use core::num::NonZero;
use core::{convert, iter};
use std::collections::{BTreeMap, BTreeSet, HashSet};

use bollard::models::ContainerSummary;
use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use oci_spec::image::{Digest, Platform};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Segment};
use zirbana_docker::ProjectClient;
use zirbana_docker::containers::names;
use zirbana_state::Scope;

use super::fleet::Fleet;
use crate::DeploymentError;
use crate::application::container::is_over;
use crate::application::image::{Builds, discard_unneeded};
use crate::host::ownership::Component;
use crate::state::Snapshot;
use crate::state::release::Release;
use crate::state::retention::{OpenJobs, Retained};
use crate::state::work::workloads::TaskRun;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Fleet<'_> {
    pub(super) async fn sweep(&self, apps: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let open = state.rolling_apps().chain(self.unsettled_copies(&state)?.into_iter().map(|process| process.app)).map(|app| Address::from(&app)).collect::<BTreeSet<_>>();
        let settled = apps - &open;
        if settled.is_empty() {
            return Ok(());
        }
        let sweeping = self.claimed(Scope::write(&settled), "remove what no release needs", async |claimed| {
            let (claim, state) = (claimed.claim, claimed.state());
            let jobs = Box::pin(claimed.open_jobs(&state, claim.into())).await;
            let without = state.without_jobs(&jobs);
            let settling = claim.update(|state| {
                state.settle_jobs(&without, |app| claim.writes(app));
                Ok::<_, DeploymentError>(())
            });
            let recorded = settling.await;
            let discarding = self.engines().map(async |(machine, docker)| {
                let docker = claim.fenced(docker.clone());
                let discarded = state.discard_unused((machine.name(), &docker), &jobs, |app| settled.contains(app), convert::identity, iter::empty(), false).await;
                discarded.map_err(|error| error.at(machine))
            });
            DeploymentError::all(join_all(discarding).await.into_iter().chain([recorded]).filter_map(Result::err))
        });
        Box::pin(sweeping).await
    }
}

impl Snapshot {
    pub(crate) async fn needed_releases(&self, jobs: &OpenJobs, builds: &Builds<'_>, engines: &BTreeMap<&Name, Option<(ProjectClient, &Platform)>>, bound: NonZero<usize>) -> BTreeSet<Uuid> {
        let released = self.released().filter_map(|(_, request)| {
            let release = Release::read(request)?;
            let images = release.running.images.iter().filter_map(|(target, digest)| Some(Either::Left((target.try_as_machine_ref()?.name().clone(), digest.clone()))));
            Some((images.chain(release.published().map(Either::Right)).collect::<Vec<_>>(), request.id))
        });
        let released = released.collect::<Vec<_>>();
        let asking = stream::iter(released.iter().flat_map(|(images, _)| images).unique()).map(async |place| {
            let is_held = match place {
                Either::Left((machine, digest)) => match engines.get(machine) {
                    Some(Some((docker, platform))) => !matches!(docker.image(digest.as_ref(), Some(platform)).await, Ok(None)),
                    Some(None) => true,
                    None => self.hosts.contains_key(machine),
                },
                Either::Right(reference) => !matches!(builds.registry.find(reference).await, Ok(None)),
            };
            is_held.then_some(place)
        });
        let held = asking.buffer_unordered(bound.get()).filter_map(ready).collect::<HashSet<_>>().await;
        let imaged = released.iter().filter(|(images, _)| images.iter().any(|place| held.contains(place))).map(|(_, id)| *id);
        imaged.chain(self.retained(jobs).iter().filter(|release| release.runs()).map(|release| release.request.id)).collect()
    }

    pub(super) async fn discard_unused(
        &self,
        (machine, docker): (&Name, &ProjectClient),
        jobs: &OpenJobs,
        includes: impl Fn(&Address) -> bool,
        renamed: impl Fn(Name) -> Name,
        current: impl Iterator<Item = Digest>,
        is_whole: bool,
    ) -> Result<(), DeploymentError> {
        let retained = self.retained(jobs);
        let staying = retained.iter().flat_map(|release| release.containers(machine)).collect::<BTreeSet<_>>();
        let attempts = self.records.values().filter_map(TaskRun::latest).map(|run| run.id).collect::<BTreeSet<_>>();
        let owns =
            |container: &ContainerSummary| Component::read(container.labels.as_ref()).is_some_and(|component| component.app().is_some_and(|app| includes(&Segment::App(renamed(app.clone())).into())));
        let listed = docker.summaries().await?;
        let stays = |container: &ContainerSummary| names(container).chain(container.id.as_deref()).any(|name| staying.contains(name) || attempts.contains(name));
        let unused = listed.iter().filter(|container| is_over(container) && owns(container) && !stays(container)).filter_map(|container| container.id.as_deref());
        docker.remove_owned(unused).await?;
        let known = self.images_on(machine).filter(|(owner, _)| includes(&Address::from((*owner).clone()))).map(|(_, digest)| digest.clone()).collect::<Vec<_>>();
        let is_here = |on: &ComputeTarget| on.try_as_machine_ref().is_some_and(|on| on.name() == machine);
        let needed = retained.iter().flat_map(Retained::images).filter(|(on, _)| is_here(on)).map(|(_, digest)| digest.clone()).chain(current).collect::<Vec<_>>();
        discard_unneeded(docker, &known, &needed, is_whole).await
    }
}
