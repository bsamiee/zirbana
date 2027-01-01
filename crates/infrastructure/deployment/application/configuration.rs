use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::errors::Site;
use zirbana::names::{Key, VariableName};
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana::resource::connection::Property;
use zirbana_placement::connection::{Binding, Bindings, Servers};
use zirbana_placement::resources::Run;
use zirbana_placement::services::Hosting;
use zirbana_reachability::networks::Reach;
use zirbana_reachability::paths::{Namespace, Path};

use super::Version;
use super::image::Runnable;
use crate::DeploymentError;
use crate::definition::values::{Inputs, Issuer, Suppliers, Unstarted, Values};
use crate::grants::Grants;
use crate::grants::imports::Imports;
use crate::host::ownership::telemetry_endpoint;
use crate::network::connectivity::private_routes::PrivateRoutes;
use crate::network::connectivity::{Connectivity, Probe};
use crate::observation::session_exporter;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) enum Origin {
    Checkout,
    Session { id: Uuid, revision: Option<String> },
    Release(Uuid),
}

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
        requests: impl IntoIterator<Item = (&'request App, &'request Key)>,
        trust: Option<String>,
        read: impl FnOnce(&Connected<'_>) -> Result<T, DeploymentError>,
    ) -> Result<(T, BTreeMap<Address, Path<Address>>), DeploymentError> {
        let connectivity = self.connectivity;
        let from = match probe {
            Probe::Host(_) => NEVec::new(connectivity.caller(on.into(), Namespace::Host)),
            Probe::Container(_) | Probe::Pod => connectivity.callers_on(on),
        };
        let bindings = Bindings::new(&connectivity.placement.resources.instances);
        let requested = requests.into_iter().filter_map(|(app, key)| match bindings.get(self.values.view, app, key) {
            Ok(Some(Binding::Service(bound))) if matches!(bound.instance.hosting, Hosting::Machines { .. }) => Some(Ok((bound.instance.name(), bound.instance))),
            Ok(Some(Binding::Service(_) | Binding::Process(_) | Binding::Endpoint(_) | Binding::Granted(_))) => None,
            Ok(None) => Some(Err(Site::from(&app.id).refuse(format!("has no resource `{key}`")).into())),
            Err(error) => Some(Err(error.into())),
        });
        let requested = requested.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let selected = connectivity.select(&from, probe, requested.into_values()).await?;
        let servers = connectivity.servers(from.first(), &selected, trust);
        let imports = self.grants.supply(&owner.owner(), on, probe, &servers.authorities).await?;
        let private = connectivity.private_routes(owner, on, &servers.authorities)?;
        let paths = selected.into_iter().filter(|(_, path)| path.route.reach() != Reach::Machine).map(|(server, path)| (connectivity.state.services.address(&server), path));
        let supplied = read(&Connected { surroundings: self, bindings: &bindings, servers: &servers, imports: &imports, private: &private })?;
        Ok((supplied, paths.chain(private.paths).collect()))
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
            Issuer::Connection(app, key) => Ok(self.bindings.field(self.surroundings.values.view, app, (key, property), self.servers)?),
            Issuer::Granted(contract) => self.imports.field(contract, property),
            Issuer::Machine(machine) => self.surroundings.addresses.get(machine).map_or_else(|| Unstarted.value(issuer, property), |address| Ok(Some(address.as_str().into()))),
            Issuer::Workload(workload) => Ok(self.servers.workload(workload, property)?.map(SecretString::from)),
        }
    }

    fn authorities(&self) -> &str { &self.servers.authorities }
    fn certificates(&self) -> BTreeMap<String, String> { self.servers.certificates().into_iter().chain(self.imports.certificates.clone()).chain(self.private.certificates.clone()).collect() }

    fn shared_inputs(&self) -> Inputs {
        let variables = self.private.variables.iter().map(|(name, value)| (name.clone(), value.as_str().into()));
        Inputs { variables: variables.collect(), networks: self.imports.networks.clone(), hosts: self.private.hosts.clone(), ..Inputs::default() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Version {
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
                let exporter = match origin {
                    Origin::Release(_) => declared,
                    Origin::Checkout | Origin::Session { .. } => session_exporter(declared, telemetry_endpoint(), inputs.variables.keys().map(String::as_str)),
                };
                (inputs, None, exporter)
            }
        };
        Ok(Self { app: app.clone(), run, image, is_routed: false, origin, inputs, site, exporter })
    }
}
