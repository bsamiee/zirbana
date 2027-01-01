use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use bollard::models::DeviceRequest;
use futures::future::LocalBoxFuture;
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::names::VariableName;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana::resource::connection::{Connection, Property};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, ProjectClient};
use zirbana_placement::connection::{Binding, Bindings, Servers};
use zirbana_placement::inventory::Evidence;
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::Run;
use zirbana_placement::services::Hosting;
use zirbana_reachability::paths::Path;
use zirbana_service_manager::runs::{Dispatch, Outcome};
use zirbana_telemetry::ServiceIdentity;

use self::container::DockerRuntime;
use self::image::Runnable;
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::definition::values::{Inputs, Issuer, Suppliers, Unstarted, Values};
use crate::grants::Grants;
use crate::grants::imports::Imports;
use crate::host::ownership::telemetry_endpoint;
use crate::machines::hosts::Facts;
use crate::network::connectivity::callers::Relocation;
use crate::network::connectivity::hosts::Reports;
use crate::network::connectivity::private_routes::PrivateRoutes;
use crate::network::connectivity::{Connectivity, Probe};
use crate::observation::{instrumentation, session_exporter};
use crate::operator::{Claimed, Operator};
use crate::state::release::ReleaseVersion;
use crate::state::replicas::{Member, Replicas};
use crate::state::work::workloads::Generation;
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod builders;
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

// --- [PLACES]

#[async_trait(?Send)]
pub(crate) trait Attempts {
    async fn supervise(&self, attempt: &str, limit: Option<Duration>, before_start: LocalBoxFuture<'_, Result<Dispatch, DeploymentError>>) -> Result<Outcome, DeploymentError>;
    async fn outcome(&self, attempt: &str) -> Result<Option<Outcome>, DeploymentError>;
    async fn output(&self, attempt: &str, lines: usize) -> Result<Option<String>, DeploymentError>;
    async fn discard(&self, attempt: &str) -> Result<(), DeploymentError>;
}

#[async_trait(?Send)]
pub(crate) trait Runtime {
    fn target(&self) -> Option<ComputeTarget>;
    fn attempts(&self) -> &dyn Attempts;
    fn probe(&self) -> Probe<'_>;
    async fn image(&self, release: &ReleaseVersion<'_>) -> Result<Option<Runnable>, DeploymentError>;
    async fn create(&self, version: &Version, copy: Option<(&str, &Member)>) -> Result<String, DeploymentError>;
    async fn occupied_ports(&self) -> Result<BTreeSet<NonZero<u16>>, DeploymentError> { Ok(BTreeSet::new()) }
    async fn reserve(&self, _: &Version, _: usize) -> Result<(), DeploymentError> { Ok(()) }
    async fn room(&self, _: Option<&String>, _: &Run<()>, _: &ReleaseVersion<'_>) -> Result<Option<usize>, DeploymentError> { Ok(None) }
    async fn find(&self, copy: &str) -> Result<Option<Presence>, DeploymentError>;
    async fn is_ready(&self, copy: &str) -> Result<bool, DeploymentError> { Ok(self.find(copy).await?.is_some_and(|found| found.is_active)) }
    async fn resume(&self, copy: &str, member: &Member, until: Option<Timestamp>) -> Result<Resumed, DeploymentError>;
    async fn adopt(&self, version: &Version, name: &str, member: &Member, applies: bool) -> Result<bool, DeploymentError>;
    async fn stop(&self, copy: &str) -> Result<(), DeploymentError> { self.discard(copy).await }
    async fn discard(&self, copy: &str) -> Result<(), DeploymentError>;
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

    async fn supply(&self, state: &Snapshot, runtime: &dyn Runtime, on: &ComputeTarget, reference: &ProcessReference, release: &ReleaseVersion<'_>) -> Result<Supply, DeploymentError> {
        let id = &reference.app;
        let (document, serving, planned);
        let (operator, placement) = if self.is_placed(id, release) {
            (self.operator(), self.placement())
        } else {
            document = self.operator().serving_document(state, Some((id, release)))?;
            serving = self.operator().with_document(&document)?;
            planned = serving.place(&state.intent(&serving)?, Some(NEBTreeSet::new(id.into())), self.evidence(state)).await?;
            (&serving, &planned)
        };
        let image = runtime.image(release).await?.ok_or_else(|| DeploymentError::unsupplied(Address::from(id).child(Segment::Artifacts).into(), "image"))?;
        let (secrets, grants) = self.sources(state).await?;
        let (values, connectivity) = (Values { secrets: &secrets.names, ..operator.values() }, operator.connectivity(placement, state, self.reports()));
        let surroundings = Surroundings { values, connectivity: &connectivity, grants, addresses: self.addresses() };
        let app = operator.require::<App>(id)?;
        let process = app.process(&reference.process).ok_or_else(|| DeploymentError::unplanned(&reference.process))?;
        let run = Run::of(process, operator.environment.rule(&reference.into()));
        let program = values.process(app, &reference.process);
        let used = app.connections().chain(program.connections());
        let read = |connected: &Connected<'_>| Version::new(values, app, run, image, Origin::Release(release.release), connected, on.try_as_machine_ref());
        let (version, paths) = surroundings.connect(on, &runtime.probe(), program.owner(), used, None, read).await?;
        let version = Version { is_routed: placement.is_routed(&reference.into()), ..version };
        Ok(Supply { version, paths, credentials: state.app_generations(values, app, &placement.resources.instances) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Presence {
    pub is_active: bool,
    pub started: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resumed {
    pub id: String,
    pub ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    pub is_ready: bool,
}

pub(crate) struct ContainerHost<'run> {
    pub machine: &'run Id<{ Kind::Machine }>,
    pub docker: &'run ProjectClient,
    pub daemon: &'run Daemon,
    pub observed: &'run Observation,
    pub devices: &'run BTreeMap<String, DeviceRequest>,
    pub facts: Option<&'run Facts>,
}

// --- [CONNECTIONS]

pub(crate) struct Surroundings<'run> {
    pub values: Values<'run>,
    pub connectivity: &'run Connectivity<'run>,
    pub grants: &'run Grants,
    pub addresses: BTreeMap<Id<{ Kind::Machine }>, String>,
}

impl Surroundings<'_> {
    pub(crate) async fn connect<'request, T>(
        &self,
        on: &ComputeTarget,
        probe: &Probe<'_>,
        owner: &Address,
        requests: impl IntoIterator<Item = Connection<'request>>,
        trust: Option<String>,
        read: impl FnOnce(&Connected<'_>) -> Result<T, DeploymentError>,
    ) -> Result<(T, BTreeMap<Address, Path<Address>>), DeploymentError> {
        let connectivity = self.connectivity;
        let bindings = Bindings::new(&connectivity.placement.resources.instances);
        let requested = requests.into_iter().filter_map(|connection| match bindings.get(self.values.view, connection) {
            Ok(Binding::Service(bound)) if matches!(bound.instance.hosting, Hosting::Machines { .. }) => Some(Ok((bound.instance.name(), bound.instance))),
            Ok(Binding::Service(_) | Binding::Process(_) | Binding::Endpoint(_) | Binding::Granted(_)) => None,
            Err(error) => Some(Err(error.into())),
        });
        let requested = requested.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let (servers, paths) = connectivity.connect(on, probe, requested.into_values(), trust).await?;
        let imports = self.grants.supply(&owner.owner(), on, probe, &servers.authorities).await?;
        let private = connectivity.private_routes(owner, on, &servers.authorities)?;
        let supplied = read(&Connected { surroundings: self, bindings: &bindings, servers: &servers, imports: &imports, private: &private })?;
        Ok((supplied, paths.into_iter().chain(private.paths).collect()))
    }
}

pub(crate) struct Connected<'connected> {
    surroundings: &'connected Surroundings<'connected>,
    bindings: &'connected Bindings<'connected, Hosting>,
    servers: &'connected Servers<'connected>,
    imports: &'connected Imports,
    private: &'connected PrivateRoutes,
}

impl Suppliers for Connected<'_> {
    fn connections(&self, app: &App) -> Result<Vec<(VariableName, SecretString)>, DeploymentError> {
        let view = self.surroundings.values.view;
        Ok(self.bindings.connect(view, app, self.servers)?.into_iter().chain(self.imports.variables(view, app)).collect())
    }

    fn value(&self, issuer: &Issuer<'_>, property: Property) -> Result<Option<SecretString>, DeploymentError> {
        match issuer {
            &Issuer::Connection(connection) => Ok(self.bindings.field(self.surroundings.values.view, connection, property, self.servers)?),
            Issuer::Granted(contract) => self.imports.field(contract, property),
            Issuer::Machine(machine) => self.surroundings.addresses.get(machine).map_or_else(|| Unstarted.value(issuer, property), |address| Ok(Some(address.as_str().into()))),
            Issuer::Workload(workload) => Ok(self.servers.workload(workload, property)?.map(SecretString::from)),
        }
    }

    fn authorities(&self) -> &str { &self.servers.authorities }
    fn certificates(&self) -> BTreeMap<String, String> { self.servers.certificates().into_iter().chain(self.imports.certificates()).chain(self.private.certificates.clone()).collect() }

    fn shared_inputs(&self) -> Inputs {
        let variables = self.private.variables.iter().map(|(name, value)| (name.clone(), value.as_str().into()));
        Inputs { variables: variables.collect(), networks: self.imports.networks.clone(), hosts: self.private.hosts.clone(), ..Inputs::default() }
    }
}

// --- [VERSIONS]

#[derive(Debug, Clone)]
pub(crate) enum Origin {
    Checkout,
    Session { id: Uuid, revision: Option<String> },
    Release(Uuid),
}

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

    pub(crate) fn new(values: Values<'_>, app: &App, run: Run<()>, image: Runnable, origin: Origin, suppliers: &impl Suppliers, on: Option<&Id<{ Kind::Machine }>>) -> Result<Self, DeploymentError> {
        let (process, connections) = (&run.process.process, suppliers.connections(app)?.into_iter().map(|(name, value)| (name.to_string(), value)));
        let (inputs, site, exporter) = match app.source {
            Source::Files(_) => {
                let read = values.reader(app).resolve(suppliers)?.variables.into_iter().chain(connections);
                let site = serde_json::to_vec(&read.map(|(name, value)| (name, value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>())?;
                (values.environment(app, process).resolve(suppliers)?, Some(site), Vec::new())
            }
            Source::Base(_) | Source::Dockerfile(_) | Source::Image(_) => {
                let inputs = values.process(app, process).resolve(suppliers)?;
                let inputs = Inputs { variables: connections.chain(inputs.variables).collect(), ..inputs };
                let declared = values.destinations(on)?.variables().collect();
                let receiver = (!matches!(origin, Origin::Release(_))).then(telemetry_endpoint);
                let exporter = session_exporter(declared, receiver, inputs.variables.keys().map(String::as_str));
                (inputs, None, exporter)
            }
        };
        Ok(Self { app: app.clone(), run, image, is_routed: false, origin, inputs, site, exporter })
    }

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

pub(crate) struct Supply {
    pub version: Version,
    pub paths: BTreeMap<Address, Path<Address>>,
    pub credentials: BTreeSet<Generation>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn listening(port: NonZero<u16>) -> (&'static str, String) { ("PORT", port.to_string()) }
