use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};

use secrecy::{ExposeSecret, SecretString};
use zirbana::app::App;
use zirbana::declaration::Lookup;
use zirbana::names::{Key, Name, VariableName};
use zirbana::reference::Address;
use zirbana::resource::connection::Property;
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{self, Binding, Bindings, Servers, Serving};
use zirbana_placement::services::Instance;
use zirbana_reachability::paths;

use crate::DeploymentError;
use crate::definition::values::{Issuer, Suppliers, Values};
use crate::services::own_proxy;
use crate::state::checkouts::PublishedWorkload;
use crate::state::record::Record;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Reader {
    Container,
    Daemon,
    Program,
    Browser,
}

impl Reader {
    const fn endpoint(self, PublishedWorkload { public, local, network }: &PublishedWorkload) -> &paths::Endpoint {
        match self {
            Self::Container => network,
            Self::Daemon | Self::Program => local,
            Self::Browser => public,
        }
    }
}

pub(crate) struct LocalValues<'held> {
    pub values: Values<'held>,
    apps: &'held [App],
    machine: String,
    bindings: Bindings<'held, ServiceEngine>,
    servers: Servers<'held>,
    published: BTreeMap<Address, PublishedWorkload>,
}

impl<'held> LocalValues<'held> {
    pub(crate) fn new(values: Values<'held>, reader: Reader, apps: &'held [App], instances: &'held [Instance], record: &'held Record, published: BTreeMap<Address, PublishedWorkload>) -> Self {
        let (binding, machine, named) = match reader {
            Reader::Container => (paths::Binding::Bridge { projects: BTreeSet::new() }, HOST_ALIAS.to_owned(), Some(values.named())),
            Reader::Daemon | Reader::Program | Reader::Browser => (paths::Binding::Loopback, Ipv4Addr::LOCALHOST.to_string(), None),
        };
        let services = servers(instances, record, &binding);
        let running = published.iter().map(|(workload, published)| (workload.clone(), reader.endpoint(published).clone()));
        let workloads = named.into_iter().flatten().chain(running).collect();
        Self { values, apps, machine, bindings: Bindings::new(instances), servers: Servers { services, workloads, .. }, published }
    }

    pub(crate) fn trusting(self, authorities: String) -> Self { Self { servers: Servers { authorities: authorities.into(), ..self.servers }, ..self } }

    pub(crate) fn connection(&self, app: &App, key: &Key) -> Result<Option<(&'held Name, BTreeMap<Property, String>)>, DeploymentError> {
        let Some(connection) = self.requested(app)?.connection(key) else { return Ok(None) };
        let binding = self.bindings.get(self.values.view, connection)?;
        let Binding::Service(service) = &binding else { return Ok(None) };
        let values = connection.interface().properties().iter().filter_map(|&property| {
            let value = self.servers.value(connection.app, &binding, property).transpose()?;
            Some(value.map(|value| (property, value.expose_secret().to_owned())))
        });
        Ok(Some((service.instance.name(), values.collect::<Result<_, _>>()?)))
    }

    fn requested(&self, app: &App) -> Result<&'held App, DeploymentError> { Ok(self.apps.require(&app.id)?) }
}

impl Suppliers for LocalValues<'_> {
    fn value(&self, issuer: &Issuer<'_>, property: Property) -> Result<Option<SecretString>, DeploymentError> {
        match issuer {
            Issuer::Connection(connection) => {
                let connection = self.requested(connection.app)?.connection(connection.key).ok_or_else(|| issuer.unsupplied(property))?;
                Ok(self.bindings.field(self.values.view, connection, property, &self.servers)?)
            }
            Issuer::Machine(_) => Ok(Some(self.machine.as_str().into())),
            Issuer::Workload(workload) if property == Property::PublicUrl => {
                let url = self.published.get(*workload).and_then(PublishedWorkload::url).ok_or_else(|| issuer.unsupplied(property))?;
                Ok(Some(url.as_str().into()))
            }
            Issuer::Workload(workload) => Ok(self.servers.workload(workload, property)?.map(SecretString::from)),
            Issuer::Granted(_) => Err(issuer.unsupplied(property)),
        }
    }

    fn connections(&self, app: &App) -> Result<Vec<(VariableName, SecretString)>, DeploymentError> { Ok(self.bindings.connect(self.values.view, self.requested(app)?, &self.servers)?) }
    fn authorities(&self) -> &str { &self.servers.authorities }
    fn certificates(&self) -> BTreeMap<String, String> { self.servers.certificates() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn servers<'record>(instances: &[Instance], record: &'record Record, binding: &paths::Binding<()>) -> BTreeMap<Name, Serving<'record>> {
    let shared = instances.iter().find(|instance| instance.hosting == ServiceEngine::Traefik).map(Instance::name);
    let servers = instances.iter().map(|instance| {
        let name = instance.name();
        let proxy = shared.cloned().or_else(|| own_proxy(name).ok());
        let listener = instance.listener(binding.clone(), proxy.as_ref(), &record.published(name, None), None, str::to_owned);
        let endpoint = listener.and_then(|listener| connection::Endpoint::new(instance.category, &listener.endpoints));
        (name.clone(), Serving { endpoint, credentials: record.credentials(name) })
    });
    servers.collect()
}
