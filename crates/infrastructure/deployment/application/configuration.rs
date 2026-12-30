use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::Process;
use zirbana::app::source::Source;
use zirbana::errors::Site;
use zirbana::names::{Hostname, Key, Name, VariableName};
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, RecordedAddress};
use zirbana::resource::connection::Property;
use zirbana_docker::{Docker, SharedNetwork};
use zirbana_placement::connection::{Binding, Bindings, Servers};
use zirbana_placement::services::{Hosting, Instance};
use zirbana_reachability::paths::{Caller, Namespace, Path, Reach};
use zirbana_ssh::Client;

use crate::DeploymentError;
use crate::definition::values::{FileInput, Inputs, LocalValues, Suppliers, Unstarted, Values};
use crate::grants::Grants;
use crate::grants::imports::Imports;
use crate::host::ownership::telemetry_endpoint;
use crate::network::connectivity::private_routes::PrivateRoutes;
use crate::network::connectivity::{Connectivity, Probe};
use crate::observation::{destinations, session_exporter};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONFIGURATIONS]

pub(crate) struct Configuration {
    pub(super) variables: BTreeMap<String, SecretString>,
    pub(super) files: Vec<FileInput>,
    pub(super) site: Option<Vec<u8>>,
    pub(super) exporter: Vec<(String, String)>,
    pub(super) origin: Origin,
    pub(super) networks: BTreeSet<SharedNetwork>,
    pub(super) hosts: BTreeSet<(Hostname, IpAddr)>,
}

#[derive(Debug, Clone)]
pub(crate) enum Origin {
    Checkout,
    Session { id: Uuid, revision: Option<String> },
    Release(Uuid),
}

// --- [CONNECTIONS]

pub(crate) struct Surroundings<'run> {
    pub values: Values<'run>,
    pub connectivity: &'run Connectivity<'run>,
    pub grants: &'run Grants,
    pub addresses: BTreeMap<Id<{ Kind::Machine }>, String>,
}

impl<'run> Surroundings<'run> {
    pub(crate) async fn connect<'request, T>(
        &self,
        (on, connection, docker): (&Id<{ Kind::Machine }>, &Client, &Docker),
        owner: &Address,
        requests: impl IntoIterator<Item = (&'request App, &'request Key)>,
        trust: Option<String>,
        read: impl FnOnce(&Connected<'_>) -> Result<T, DeploymentError>,
    ) -> Result<(T, BTreeMap<Address, Path<Address>>), DeploymentError> {
        let Self { connectivity, .. } = self;
        let (machine, host) = (zirbana_machine::Machine::from(connection.clone()), Address::from(on));
        let (namespace, probe) = match &trust {
            Some(_) => (Namespace::Host, Probe::Host(&machine)),
            None => (Namespace::Container, Probe::Container { docker, project: connectivity.project }),
        };
        let caller = Caller { host: &host, namespace, project: &connectivity.own };
        let selected = connectivity.select(&caller, &probe, self.instances(requests)?).await?;
        self.supply((&caller, &on.clone().into(), &probe), owner, selected, trust, read).await
    }

    pub(crate) async fn connect_pods<'request, T>(
        &self,
        on: &Id<{ Kind::Cluster }>,
        owner: &Address,
        requests: impl IntoIterator<Item = (&'request App, &'request Key)>,
        read: impl FnOnce(&Connected<'_>) -> Result<T, DeploymentError>,
    ) -> Result<(T, BTreeMap<Address, Path<Address>>), DeploymentError> {
        let place = ComputeTarget::from(on.clone());
        let position = self.connectivity.position(&place);
        let (host, namespace) = position.first();
        let caller = Caller { host, namespace: *namespace, project: &self.connectivity.own };
        let selected = self.connectivity.common(&place, self.instances(requests)?)?;
        self.supply((&caller, &place, &Probe::Pod), owner, selected, None, read).await
    }

    fn instances<'request>(&self, requests: impl IntoIterator<Item = (&'request App, &'request Key)>) -> Result<Vec<&'run Instance<Hosting>>, DeploymentError> {
        let placement = self.connectivity.placement;
        let (view, bindings) = (self.values.view(), Bindings::new(&placement.resources.instances));
        let requested = requests.into_iter().filter_map(|(app, key)| match bindings.get(view, app, key) {
            Ok(Some(Binding::Service(bound))) => Some(Ok(bound.instance.name())),
            Ok(Some(Binding::Process(_) | Binding::Endpoint(_) | Binding::Granted(_))) => None,
            Ok(None) => Some(Err(Site::from(&app.id).refuse(format!("has no resource `{key}`")).into())),
            Err(error) => Some(Err(error.into())),
        });
        let requested = requested.collect::<Result<BTreeSet<_>, DeploymentError>>()?;
        Ok(placement.resources.instances.iter().filter(|instance| matches!(instance.hosting, Hosting::Machines { .. }) && requested.contains(instance.name())).collect())
    }

    async fn supply<T>(
        &self,
        (caller, on, probe): (&Caller<'_, Address, EnvironmentAddress>, &ComputeTarget, &Probe<'_>),
        owner: &Address,
        selected: BTreeMap<Name, Path<Address>>,
        trust: Option<String>,
        read: impl FnOnce(&Connected<'_>) -> Result<T, DeploymentError>,
    ) -> Result<(T, BTreeMap<Address, Path<Address>>), DeploymentError> {
        let Self { connectivity, .. } = self;
        let bindings = Bindings::new(&connectivity.placement.resources.instances);
        let servers = connectivity.servers(caller, &selected, trust);
        let imports = self.grants.supply(&owner.root().clone().into(), on, probe, &servers.authorities).await?;
        let private = connectivity.private_routes(owner, on, &servers.authorities)?;
        let paths = selected.into_iter().filter(|(_, path)| path.route.reach() != Reach::Machine).map(|(server, path)| (connectivity.state.services.address(&server), path));
        let supplied = read(&Connected { surroundings: self, on, bindings: &bindings, servers: &servers, imports: &imports, private: &private })?;
        Ok((supplied, paths.chain(private.paths).collect()))
    }
}

pub(crate) struct Connected<'connected> {
    surroundings: &'connected Surroundings<'connected>,
    on: &'connected ComputeTarget,
    bindings: &'connected Bindings<'connected, Hosting>,
    servers: &'connected Servers<'connected>,
    imports: &'connected Imports,
    private: &'connected PrivateRoutes,
}

impl Suppliers for Connected<'_> {
    fn connection(&self, app: &App, key: &Key, property: Property) -> Result<Option<SecretString>, DeploymentError> {
        Ok(self.bindings.field(self.surroundings.values.view(), app, (key, property), self.servers)?)
    }

    fn granted(&self, contract: &RecordedAddress, property: Property) -> Result<Option<SecretString>, DeploymentError> { self.imports.field(contract, property) }

    fn machine(&self, machine: &Id<{ Kind::Machine }>) -> Result<String, DeploymentError> { self.surroundings.addresses.get(machine).cloned().map_or_else(|| Unstarted.machine(machine), Ok) }

    fn workload(&self, workload: &Address, property: Property) -> Result<Option<String>, DeploymentError> { Ok(self.servers.workload(workload, property)?) }

    fn authorities(&self) -> &str { &self.servers.authorities }

    fn networks(&self) -> BTreeSet<SharedNetwork> { self.imports.networks.clone() }

    fn certificates(&self) -> BTreeMap<String, String> { self.servers.certificates().into_iter().chain(self.imports.certificates.clone()).chain(self.private.certificates.clone()).collect() }

    fn variables(&self) -> BTreeMap<String, String> { self.private.variables.clone() }

    fn hosts(&self) -> BTreeSet<(Hostname, IpAddr)> { self.private.hosts.clone() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn released(values: Values<'_>, app: &App, process: (&Name, &Process), release: Uuid, connected: &Connected<'_>) -> Result<Configuration, DeploymentError> {
    let direct = connected.bindings.connect(values.view(), app, connected.servers)?;
    let provided = direct.into_iter().chain(connected.imports.variables(values.view(), app)).collect();
    deployed(values, app, process, Origin::Release(release), provided, (connected, connected.on.try_as_machine_ref()))
}

fn deployed(
    values: Values<'_>,
    app: &App,
    process: (&Name, &Process),
    origin: Origin,
    provided: Vec<(VariableName, SecretString)>,
    (suppliers, on): (&impl Suppliers, Option<&Id<{ Kind::Machine }>>),
) -> Result<Configuration, DeploymentError> {
    let provided = provided.into_iter().map(|(name, value)| (name.to_string(), value));
    Ok(match app.source {
        Source::Files(_) => {
            let site = values.reader(app).resolve(suppliers)?.variables.into_iter().chain(provided).map(|(name, value)| (name, value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>();
            let Inputs { variables, files, networks, hosts } = values.environment(app, process).resolve(suppliers)?;
            Configuration { variables, files, site: Some(serde_json::to_vec(&site)?), exporter: Vec::new(), origin, networks, hosts }
        }
        Source::Base(_) | Source::Dockerfile(_) | Source::Image(_) => {
            let exporter = destinations(values.document, values.environment, on, |name| values.secrets.get(name.as_ref()))?.variables().collect();
            let Inputs { variables, files, networks, hosts } = values.process(app, process).resolve(suppliers)?;
            Configuration { variables: provided.chain(variables).collect(), files, site: None, exporter, origin, networks, hosts }
        }
    })
}

pub(crate) fn local(local: &LocalValues<'_>, app: &App, process: (&Name, &Process), origin: Origin) -> Result<Configuration, DeploymentError> {
    let configuration = deployed(local.values, app, process, origin, local.app(app)?, (local, None))?;
    let exporter = session_exporter(configuration.exporter, telemetry_endpoint(), configuration.variables.keys().map(String::as_str));
    Ok(Configuration { exporter, ..configuration })
}
