use std::collections::BTreeSet;

use futures::future::OptionFuture;
use jiff::Timestamp;
use zirbana::app::App;
use zirbana::names::{Key, Name};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_placement::inventory::Evidence;
use zirbana_placement::placement::Placement;

use super::Deploying;
use super::hosts;
use crate::DeploymentError;
use crate::application::configuration::{Connected, Surroundings};
use crate::application::container::DockerRuntime;
use crate::application::image::Runnable;
use crate::application::pods::{self, PodRuntime};
use crate::application::runtime::{Platform, Runtime, Supply};
use crate::definition::target;
use crate::definition::values::Values;
use crate::errors::refused;
use crate::machines::connections::unreached;
use crate::network::connectivity::Connectivity;
use crate::plan::inventory::demand;
use crate::releases::standing::{Edition, Host, supply, unprepared};
use crate::state::release::ReleaseVersion;
use crate::state::{Claim, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    fn reached(&self, on: &ComputeTarget) -> Result<(&Id<{ Kind::Machine }>, &hosts::Runtime), DeploymentError> {
        let machine = on.try_as_machine_ref().ok_or_else(|| refused(&on.into(), "is no machine"))?;
        let host = self.host(machine.name()).map_err(|error| unreached(on, error))?;
        host.ready().map(|runtime| (&host.machine.id, runtime)).map_err(|error| unreached(on, error))
    }
}

impl Deploying<'_> {
    pub(super) async fn supplied_pods<'request, T>(
        &self,
        cluster: &Id<{ Kind::Cluster }>,
        owner: &Address,
        requests: impl IntoIterator<Item = (&'request App, &'request Key)>,
        read: impl FnOnce(&Connected<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let state = self.claim.state();
        let connectivity = self.connectivity_with(&state, |_| None);
        let surroundings = Surroundings { values: self.values(), connectivity: &connectivity, grants: &self.grants, addresses: self.addresses() };
        let (supplied, given) = surroundings.connect_pods(cluster, owner, requests, read).await?;
        self.record_paths(owner, &cluster.into(), &given).await?;
        Ok(supplied)
    }
}

impl Platform for Deploying<'_> {
    fn placement(&self) -> &Placement { &self.placement }

    fn evidence(&self) -> Evidence { demand::standing(&self.operator, self.named, (self.inventory, &self.claim.state())) }

    fn connectivity<'held>(&'held self, state: &'held Snapshot) -> Connectivity<'held> { self.connectivity_with(state, |_| None) }

    fn running(&self, on: &ComputeTarget) -> Option<BTreeSet<&str>> {
        let (_, runtime) = self.reached(on).ok()?;
        Some(runtime.observed.containers.iter().filter(|container| container.is_running()).map(|container| container.id.as_str()).collect())
    }

    fn booted(&self, on: &ComputeTarget) -> Option<Timestamp> {
        let host = self.host(on.try_as_machine_ref()?.name()).ok()?;
        host.facts()?.booted(host.ready().ok()?.observed.time)
    }

    async fn runtime<'held>(&'held self, on: &ComputeTarget, claim: &'held Claim) -> Result<Runtime<'held>, DeploymentError> {
        if let ComputeTarget::Cluster(cluster) = on {
            let state = claim.state();
            return Ok(Runtime::Cluster(PodRuntime::open(&self.operator, self.named, cluster, claim, &self.connectivity_with(&state, |_| None)).await?));
        }
        let (machine, runtime) = self.reached(on)?;
        let addresses = self.connectivity_with(&claim.state(), |_| None).addresses(machine);
        Ok(Runtime::Machine(DockerRuntime { docker: claim.fenced(runtime.docker.clone()), claim, addresses, ..self.docker_runtime(machine, runtime, &runtime.docker) }))
    }

    async fn supply<T>(
        &self,
        state: &Snapshot,
        (reference, release, on): (&ProcessReference, &ReleaseVersion<'_>, &ComputeTarget),
        work: impl AsyncFnOnce(Supply<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let own = self.apps.get(reference.app.name()).filter(|app| app.declared.is_some_and(|(_, contents)| contents == release.contents));
        let composing = own.is_none().then(|| Edition::compose(self.run, &self.operator, state, self.evidence(), (&reference.app, release)));
        let edition = OptionFuture::from(composing).await.transpose()?;
        let (document, environment, placement) = match &edition {
            Some(Edition { document, placement }) => (document, target::environment(document, self.named.id.name())?, placement),
            None => (self.operator.document, self.named, self.placement()),
        };
        let acquired = own.and_then(|app| app.runnable(on).ok()).cloned();
        let (host, found) = match on {
            ComputeTarget::Cluster(cluster) => {
                let finding = acquired.is_none().then(|| pods::acquired(&self.deployment.artifacts.builds.registry, release, on));
                (Host::Cluster(cluster), OptionFuture::from(finding).await.transpose()?)
            }
            ComputeTarget::Machine(_) => {
                let (machine, hosts::Runtime { connection, docker, daemon, .. }) = self.reached(on)?;
                let finding = acquired.is_none().then(|| Runnable::released((docker, &daemon.platform), &self.operator.project, release, on));
                (Host::Machine { machine, connection, docker }, OptionFuture::from(finding).await.transpose()?)
            }
        };
        let image = acquired.or(found.flatten()).ok_or_else(|| unprepared(on, Address::from(&reference.app).child(Segment::Artifacts)))?;
        let current = |name: &Name| self.hosts.get(name)?.facts();
        let connectivity = Connectivity::new((document, environment, &self.operator.project), (placement, state, self.inventory), current);
        let values = Values { document, environment: Some(environment), ..self.values() };
        let surroundings = Surroundings { values, connectivity: &connectivity, grants: &self.grants, addresses: self.addresses() };
        supply(&surroundings, host, (reference, release.release), &image, work).await
    }
}
