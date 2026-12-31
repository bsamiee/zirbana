use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use bollard::models::DeviceRequest;
use futures::future::LocalBoxFuture;
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, ProjectClient};
use zirbana_placement::inventory::Evidence;
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::Run;
use zirbana_placement::selection::Change;
use zirbana_reachability::paths::Path;
use zirbana_reverse_proxy::traefik::Protocol;
use zirbana_service_manager::runs::{Dispatch, Outcome};
use zirbana_telemetry::ServiceIdentity;

use self::configuration::{Connected, Origin, Surroundings};
use self::container::DockerRuntime;
use self::image::Runnable;
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::definition::values::{Inputs, Values};
use crate::grants::Grants;
use crate::machines::hosts::Facts;
use crate::network::connectivity::callers::Relocation;
use crate::network::connectivity::hosts::Reports;
use crate::network::connectivity::{Connectivity, Probe};
use crate::network::ingress::Backend;
use crate::observation::instrumentation;
use crate::operator::{Claimed, Operator};
use crate::state::release::ReleaseVersion;
use crate::state::replicas::{Member, Replicas};
use crate::state::work::workloads::Generation;
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod artifacts;
pub(crate) mod builders;
pub(crate) mod configuration;
pub(crate) mod container;
pub(crate) mod copies;
pub(crate) mod daemons;
pub(crate) mod image;
pub(crate) mod observation;
pub(crate) mod pods;
pub(crate) mod sources;
pub(crate) mod task;
pub(crate) mod workloads;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VERSIONS]

pub(crate) struct Version {
    pub app: App,
    pub run: Run<()>,
    pub image: Runnable,
    pub is_routed: bool,
    pub origin: Origin,
    pub inputs: Inputs,
    pub site: Option<Vec<u8>>,
    pub exporter: Vec<(String, String)>,
}

impl Version {
    const SITE_FILE: &'static str = "/public/zirbana.json";

    const fn release(&self) -> Option<Uuid> {
        match self.origin {
            Origin::Release(id) => Some(id),
            Origin::Checkout | Origin::Session { .. } => None,
        }
    }

    fn volume_paths(&self) -> impl Iterator<Item = &String> { self.image.config.volumes.iter().flatten().filter(|path| !self.run.mounts.keys().any(|mount| mount.as_ref() == path.as_str())) }

    fn variables(&self, service: &ServiceIdentity, release: Option<Uuid>, replica: Option<&str>) -> BTreeMap<String, String> {
        let Self { inputs: Inputs { variables, .. }, site, exporter, .. } = self;
        let port = self.run.port.map(listening);
        let process = ("ZIRBANA_PROCESS", Address::from(&self.run.process).to_string());
        let release = release.map(|release| ("ZIRBANA_RELEASE", release.to_string()));
        let replica = replica.map(|replica| ("ZIRBANA_REPLICA", replica.to_owned()));
        let server = site.iter().flat_map(|_| iter::once(("SERVER_ROOT", "/public".to_owned())).chain(port.iter().map(|(_, port)| ("SERVER_PORT", port.clone()))));
        let own = iter::once(process).chain(port.clone()).chain(release).chain(replica).chain(server).map(|(variable, value)| (variable.to_owned(), value));
        let described = site.is_none().then(|| instrumentation(service, exporter, &self.app.source));
        own.chain(described.into_iter().flatten()).filter(|(variable, _)| !variables.contains_key(variable)).collect()
    }
}

// --- [COPIES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Presence {
    pub is_active: bool,
    pub started: Option<Timestamp>,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resumed {
    pub id: String,
    pub ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    pub is_ready: bool,
}

// --- [ATTEMPTS]

#[async_trait(?Send)]
pub(crate) trait Attempts {
    async fn supervise(&self, attempt: &str, limit: Option<Duration>, before_start: LocalBoxFuture<'_, Result<Dispatch, DeploymentError>>) -> Result<Outcome, DeploymentError>;

    async fn outcome(&self, attempt: &str) -> Result<Option<Outcome>, DeploymentError>;

    async fn output(&self, attempt: &str, lines: usize) -> Result<Option<String>, DeploymentError>;

    async fn discard(&self, attempt: &str) -> Result<(), DeploymentError>;
}

// --- [RUNTIMES]

#[async_trait(?Send)]
pub(crate) trait Runtime {
    fn target(&self) -> Option<ComputeTarget>;

    fn attempts(&self) -> &dyn Attempts;

    fn probe(&self) -> Probe<'_>;

    async fn image(&self, release: &ReleaseVersion<'_>) -> Result<Option<Runnable>, DeploymentError>;

    async fn create(&self, version: &Version, copy: Option<(&str, &Member)>) -> Result<String, DeploymentError>;

    // --- [COPIES]

    fn draw(&self, run: &Run<()>, release: Uuid, copies: usize, occupied: &BTreeSet<NonZero<u16>>, state: &Snapshot) -> Vec<(String, Member)>;

    async fn occupied_ports(&self) -> Result<BTreeSet<NonZero<u16>>, DeploymentError> { Ok(BTreeSet::new()) }

    async fn reserve(&self, _: &Version, _: usize) -> Result<(), DeploymentError> { Ok(()) }

    async fn room(&self, _: Option<&String>, _: &Run<()>, _: &ReleaseVersion<'_>) -> Result<Option<usize>, DeploymentError> { Ok(None) }

    async fn find(&self, copy: &str) -> Result<Option<Presence>, DeploymentError>;

    async fn is_ready(&self, copy: &str) -> Result<bool, DeploymentError> { Ok(self.find(copy).await?.is_some_and(|found| found.is_active)) }

    async fn resume(&self, copy: &str, member: &Member, until: Option<Timestamp>) -> Result<Resumed, DeploymentError>;

    async fn adopt(&self, version: &Version, name: &str, member: &Member, applies: bool) -> Result<bool, DeploymentError>;

    async fn backend(&self, copy: &str, listener: (NonZero<u16>, Protocol), places: &BTreeSet<ComputeTarget>, connectivity: &Connectivity<'_>) -> Result<Backend, DeploymentError>;

    async fn stop(&self, copy: &str) -> Result<(), DeploymentError> { self.discard(copy).await }

    async fn discard(&self, copy: &str) -> Result<(), DeploymentError>;
}

// --- [PLATFORMS]

pub(crate) struct Supply {
    pub version: Version,
    pub paths: BTreeMap<Address, Path<Address>>,
    pub credentials: BTreeSet<Generation>,
}

pub(crate) struct ContainerHost<'run> {
    pub machine: &'run Id<{ Kind::Machine }>,
    pub docker: &'run ProjectClient,
    pub daemon: &'run Daemon,
    pub observed: &'run Observation,
    pub devices: &'run BTreeMap<String, DeviceRequest>,
    pub facts: Option<&'run Facts>,
}

pub(crate) trait Platform {
    fn operator(&self) -> &Operator<'_>;

    fn placement(&self) -> &Placement;

    fn evidence(&self, state: &Snapshot) -> Evidence;

    fn reports(&self) -> Reports<'_>;

    fn addresses(&self) -> BTreeMap<Id<{ Kind::Machine }>, String>;

    fn container_host(&self, machine: &Id<{ Kind::Machine }>) -> Result<ContainerHost<'_>, DeploymentError>;

    fn is_placed(&self, app: &Id<{ Kind::App }>, release: &ReleaseVersion<'_>) -> bool;

    fn holds(&self, server: &Address) -> bool;

    async fn sources(&self, state: &Snapshot) -> Result<(&Secrets, &Grants), DeploymentError>;

    // --- [HOSTS]

    fn connectivity<'held>(&'held self, state: &'held Snapshot) -> Connectivity<'held> { self.operator().connectivity(self.placement(), state, self.reports()) }

    fn host_of(&self, on: &ComputeTarget) -> Option<ContainerHost<'_>> { self.container_host(on.try_as_machine_ref()?).ok() }

    fn relocations<'held>(&self, state: &Snapshot, copies: impl IntoIterator<Item = &'held Replicas>) -> BTreeMap<String, Relocation> {
        let connectivity = self.connectivity(state);
        let members = copies.into_iter().flat_map(|replicas| &replicas.members);
        members.filter_map(|(name, member)| Some((name.clone(), connectivity.relocation(member, |machine| self.container_host(machine).is_ok())?))).collect()
    }

    fn docker_runtime<'held>(&'held self, machine: &Id<{ Kind::Machine }>, claim: &'held Claim) -> Result<DockerRuntime<'held>, DeploymentError> {
        let ContainerHost { machine, docker, daemon, observed, devices, .. } = self.container_host(machine)?;
        let (docker, origin, addresses) = (claim.fenced(docker.clone()), self.operator().origin(), self.connectivity(&claim.state()).addresses(machine));
        Ok(DockerRuntime { docker, daemon, observed, claim, origin, machine: Some(machine), devices: Some(devices), addresses, .. })
    }

    async fn runtime<'held>(&'held self, on: &ComputeTarget, claim: &'held Claim) -> Result<Box<dyn Runtime + 'held>, DeploymentError> {
        let state = claim.state();
        match on {
            ComputeTarget::Cluster(cluster) => Ok(Box::new(Claimed::new(self.operator(), claim).pods(cluster, &self.connectivity(&state)).await?)),
            ComputeTarget::Machine(machine) => Ok(Box::new(self.docker_runtime(machine, claim)?)),
        }
    }

    // --- [RELEASES]

    async fn supply(&self, state: &Snapshot, runtime: &dyn Runtime, on: &ComputeTarget, reference: &ProcessReference, release: &ReleaseVersion<'_>) -> Result<Supply, DeploymentError> {
        let id = &reference.app;
        let (document, serving, planned);
        let (operator, placement) = if self.is_placed(id, release) {
            (self.operator(), self.placement())
        } else {
            document = self.operator().serving_document(state, Some((id, release)))?;
            serving = self.operator().with_document(&document)?;
            let change = Change { chosen: Some(NEBTreeSet::new(id.into())), .. };
            planned = serving.place(&state.intent(&serving)?, change, self.evidence(state)).await?;
            (&serving, &planned)
        };
        let image = runtime.image(release).await?.ok_or_else(|| DeploymentError::unsupplied(Address::from(id).child(Segment::Artifacts).into(), "image"))?;
        let (secrets, grants) = self.sources(state).await?;
        let (values, connectivity) = (Values { secrets: &secrets.names, ..operator.values() }, operator.connectivity(placement, state, self.reports()));
        let surroundings = Surroundings { values, connectivity: &connectivity, grants, addresses: self.addresses() };
        let app = operator.require::<App>(id)?;
        let process = app.process(&reference.process).ok_or_else(|| DeploymentError::unplanned(&reference.process))?;
        let run = Run::of(app, reference.clone(), &operator.environment.sized(reference, process));
        let program = values.process(app, &reference.process);
        let used = app.resources.keys().map(|key| (app, key)).chain(program.connections());
        let read = |connected: &Connected<'_>| Version::new(values, app, run, image, Origin::Release(release.release), connected, on.try_as_machine_ref());
        let (version, paths) = surroundings.connect(on, &runtime.probe(), program.owner(), used, None, read).await?;
        let version = Version { is_routed: placement.is_routed(&reference.into()), ..version };
        Ok(Supply { version, paths, credentials: state.app_generations(values, app, &placement.resources.instances) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn listening(port: NonZero<u16>) -> (&'static str, String) { ("PORT", port.to_string()) }
