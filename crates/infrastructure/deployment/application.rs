use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use bollard::models::{DeviceRequest, RestartPolicyNameEnum};
use futures::future::{LocalBoxFuture, OptionFuture};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::Process;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::supervision::Dispatch;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, ProjectClient};
use zirbana_placement::inventory::Evidence;
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::Run;
use zirbana_placement::selection::Change;
use zirbana_reachability::paths::Path;
use zirbana_reverse_proxy::traefik::Protocol;
use zirbana_telemetry::ServiceIdentity;

use self::configuration::{Configuration, Connected, Origin, Surroundings};
use self::container::DockerRuntime;
use self::image::Runnable;
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::definition::target;
use crate::definition::values::{Inputs, Values};
use crate::grants::Grants;
use crate::machines::hosts::Facts;
use crate::network::connectivity::hosts::Reports;
use crate::network::connectivity::{Connectivity, Probe};
use crate::network::ingress::Backend;
use crate::observation::instrumentation;
use crate::operator::{Claimed, Operator};
use crate::state::release::ReleaseVersion;
use crate::state::replicas::Member;
use crate::state::work::workloads::{Exit, Generation};
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod artifacts;
pub(crate) mod builders;
pub(crate) mod configuration;
pub(crate) mod container;
pub(crate) mod copies;
pub(crate) mod daemons;
pub(crate) mod generated_files;
pub(crate) mod image;
pub(crate) mod observation;
pub(crate) mod pods;
pub(crate) mod sources;
pub(crate) mod task;
pub(crate) mod workloads;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VERSIONS]

pub(crate) struct Version<'run> {
    pub app: Cow<'run, App>,
    pub run: Run<()>,
    pub image: Cow<'run, Runnable>,
    pub configuration: Configuration,
    pub is_routed: bool,
}

impl<'run> Version<'run> {
    const SITE_FILE: &'static str = "/public/zirbana.json";

    pub(crate) fn new(app: Cow<'run, App>, name: &Name, process: &Process, image: Cow<'run, Runnable>, configuration: Configuration) -> Self {
        let run = Run::of(&app, ProcessReference { app: app.id.clone(), process: name.clone() }, process);
        Self { app, run, image, configuration, is_routed: false }
    }

    const fn release(&self) -> Option<Uuid> {
        match self.configuration.origin {
            Origin::Release(id) => Some(id),
            Origin::Checkout | Origin::Session { .. } => None,
        }
    }

    fn volume_paths(&self) -> impl Iterator<Item = &String> { self.image.config.volumes.iter().flatten().filter(|path| !self.run.mounts.keys().any(|mount| mount.as_ref() == path.as_str())) }

    fn variables(&self, service: &ServiceIdentity, release: Option<Uuid>, replica: Option<&str>) -> BTreeMap<String, String> {
        let Configuration { inputs: Inputs { variables, .. }, site, exporter, .. } = &self.configuration;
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

#[derive(Debug)]
pub(crate) enum Outcome {
    Exited { exit: Exit, timed_out: bool },
    Refused { reason: String, is_gone: bool },
    Retired,
    Missing,
}

#[derive(Debug)]
pub(crate) enum Progress {
    Waiting,
    Running,
    Ended(Outcome),
}

pub(crate) struct Output {
    pub name: String,
    pub text: String,
}

#[async_trait(?Send)]
pub(crate) trait Attempts {
    async fn supervise(&self, attempt: &str, limit: Option<Duration>, before_start: LocalBoxFuture<'_, Result<Dispatch, DeploymentError>>) -> Result<Outcome, DeploymentError>;

    async fn progress(&self, attempt: &str) -> Result<Progress, DeploymentError>;

    async fn output(&self, attempt: &str, lines: usize) -> Result<Option<Output>, DeploymentError>;

    async fn discard(&self, attempt: &str) -> Result<(), DeploymentError>;
}

// --- [RUNTIMES]

#[async_trait(?Send)]
pub(crate) trait Runtime {
    fn target(&self) -> Option<ComputeTarget>;

    fn attempts(&self) -> &dyn Attempts;

    fn probe(&self) -> Probe<'_>;

    async fn image(&self, release: &ReleaseVersion<'_>) -> Result<Option<Runnable>, DeploymentError>;

    async fn prepare(&self, version: &Version<'_>) -> Result<String, DeploymentError>;

    // --- [COPIES]

    fn draw(&self, run: &Run<()>, release: Uuid, copies: usize, occupied: &BTreeSet<NonZero<u16>>, state: &Snapshot) -> Vec<(String, Member)>;

    async fn occupied_ports(&self) -> Result<BTreeSet<NonZero<u16>>, DeploymentError> { Ok(BTreeSet::new()) }

    async fn reserve(&self, _: &Version<'_>, _: usize) -> Result<(), DeploymentError> { Ok(()) }

    async fn room(&self, _: Option<&String>, _: &Run<()>, _: &ReleaseVersion<'_>) -> Result<Option<usize>, DeploymentError> { Ok(None) }

    async fn find(&self, copy: &str) -> Result<Option<Presence>, DeploymentError>;

    async fn run(&self, version: &Version<'_>, name: &str, member: &Member) -> Result<Resumed, DeploymentError>;

    async fn resume(&self, copy: &str, member: &Member, until: Option<Timestamp>) -> Result<Resumed, DeploymentError>;

    async fn adopt(&self, version: &Version<'_>, name: &str, member: &Member, applies: bool) -> Result<bool, DeploymentError>;

    async fn backend(&self, copy: &str, listener: (NonZero<u16>, Protocol), places: &BTreeSet<ComputeTarget>, connectivity: &Connectivity<'_>) -> Result<Backend, DeploymentError>;

    async fn stop(&self, copy: &str) -> Result<(), DeploymentError> { self.discard(copy).await }

    async fn discard(&self, copy: &str) -> Result<(), DeploymentError>;
}

// --- [PLATFORMS]

pub(crate) struct Supply {
    pub version: Version<'static>,
    pub paths: BTreeMap<Address, Path<Address>>,
    pub credentials: BTreeSet<Generation>,
}

pub(crate) struct ContainerHost<'run> {
    pub machine: &'run Id<{ Kind::Machine }>,
    pub docker: &'run ProjectClient,
    pub daemon: &'run Daemon,
    pub observed: &'run Observation,
    pub devices: &'run BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
    pub facts: Option<&'run Facts>,
}

pub(crate) trait Platform {
    fn operator(&self) -> &Operator<'_>;

    fn placement(&self) -> &Placement;

    fn evidence(&self) -> Evidence;

    fn reports(&self) -> Reports<'_>;

    fn addresses(&self) -> BTreeMap<Id<{ Kind::Machine }>, String>;

    fn container_host(&self, on: &ComputeTarget) -> Result<ContainerHost<'_>, DeploymentError>;

    fn is_placed(&self, app: &Id<{ Kind::App }>, release: &ReleaseVersion<'_>) -> bool;

    async fn sources(&self, state: &Snapshot) -> Result<(&Secrets, &Grants), DeploymentError>;

    // --- [HOSTS]

    fn connectivity<'held>(&'held self, state: &'held Snapshot) -> Connectivity<'held> { self.operator().connectivity(self.placement(), state, self.reports()) }

    fn running(&self, on: &ComputeTarget) -> Option<BTreeSet<&str>> {
        let ContainerHost { observed, .. } = self.container_host(on).ok()?;
        Some(observed.containers.iter().filter(|container| container.is_running()).map(|container| container.id.as_str()).collect())
    }

    fn booted(&self, on: &ComputeTarget) -> Option<Timestamp> {
        let ContainerHost { facts, observed, .. } = self.container_host(on).ok()?;
        facts?.booted(observed.time)
    }

    fn docker_runtime<'held>(&'held self, on: &ComputeTarget, claim: &'held Claim) -> Result<DockerRuntime<'held>, DeploymentError> {
        let ContainerHost { machine, docker, daemon, observed, devices, .. } = self.container_host(on)?;
        let state = claim.state();
        Ok(DockerRuntime {
            docker: claim.fenced(docker.clone()),
            daemon,
            observed,
            claim,
            origin: self.operator().origin(),
            machine: Some(machine),
            devices: Some(devices),
            addresses: self.connectivity(&state).addresses(machine),
            declared: BTreeSet::new(),
            restart: RestartPolicyNameEnum::UNLESS_STOPPED,
        })
    }

    async fn runtime<'held>(&'held self, on: &ComputeTarget, claim: &'held Claim) -> Result<Box<dyn Runtime + 'held>, DeploymentError> {
        let state = claim.state();
        match on {
            ComputeTarget::Cluster(cluster) => Ok(Box::new(Claimed::new(self.operator(), claim).pods(cluster, &self.connectivity(&state)).await?)),
            ComputeTarget::Machine(_) => Ok(Box::new(self.docker_runtime(on, claim)?)),
        }
    }

    // --- [RELEASES]

    async fn supply(&self, state: &Snapshot, runtime: &dyn Runtime, on: &ComputeTarget, reference: &ProcessReference, release: &ReleaseVersion<'_>) -> Result<Supply, DeploymentError> {
        let (operator, id) = (self.operator(), &reference.app);
        let placing = (!self.is_placed(id, release)).then(|| operator.place_release(state, self.evidence(), (id, release)));
        let placed = OptionFuture::from(placing).await.transpose()?;
        let composed = placed.as_ref().map(|(document, _)| operator.with_document(document)).transpose()?;
        let (operator, placement) = (composed.as_ref().unwrap_or(operator), placed.as_ref().map_or(self.placement(), |(_, placement)| placement));

        let image = runtime.image(release).await?.ok_or_else(|| DeploymentError::unsupplied(Address::from(id).child(Segment::Artifacts).into(), "image"))?;
        let (secrets, grants) = self.sources(state).await?;
        let (values, connectivity) = (Values { secrets: &secrets.names, ..operator.values() }, operator.connectivity(placement, state, self.reports()));
        let surroundings = Surroundings { values, connectivity: &connectivity, grants, addresses: self.addresses() };
        let app = operator.require::<App>(id)?;
        let process = app.process(&reference.process).ok_or_else(|| DeploymentError::Unplanned { name: reference.process.clone() })?;
        let process = operator.environment.sized(reference, process);
        let program = values.process(app, (&reference.process, &process));
        let used = app.resources.keys().map(|key| (app, key)).chain(program.connections());
        let read = |connected: &Connected<'_>| configuration::released(values, app, (&reference.process, &process), release.release, connected);
        let (configuration, paths) = surroundings.connect(on, &runtime.probe(), program.owner(), used, None, read).await?;

        let version = Version::new(Cow::Owned(app.clone()), &reference.process, &process, Cow::Owned(image), configuration);
        let credentials = state.app_generations(values, app, &placement.resources.instances);
        Ok(Supply { version: Version { is_routed: placement.is_routed(&reference.into()), ..version }, paths, credentials })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    async fn place_release(&self, state: &Snapshot, evidence: Evidence, (app, release): (&Id<{ Kind::App }>, &ReleaseVersion<'_>)) -> Result<(Document, Placement), DeploymentError> {
        let document = self.serving_document(state, Some((app, release)))?;
        let placement = {
            let operator = self.with_document(&document)?;
            let intent = target::placement(&document, operator.environment, &state.native())?;
            operator.place(&intent, Change { chosen: Some(NEBTreeSet::new(app.into())), .. }, evidence).await?
        };
        Ok((document, placement))
    }
}

pub(crate) fn listening(port: NonZero<u16>) -> (&'static str, String) { ("PORT", port.to_string()) }
