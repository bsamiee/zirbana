use core::{convert, net::Ipv4Addr, num::NonZero};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::OnceLock;

use http::uri::Scheme;
use itertools::{Either, Itertools};
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde_json::{Value, json};
use zirbana::app::App;
use zirbana::app::process::Process;
use zirbana::app::source;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::file::{FileMode, FileOwner, ProgramFile};
use zirbana::hosting::ServiceKind;
use zirbana::names::{Key, Name, VariableName};
use zirbana::overrides::Binding;
use zirbana::program::{Destination, Input};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference, RecordedAddress, Segment};
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::route::{Addressed, Visibility};
use zirbana::values::{Content, Field, Source, Supplier, View};
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Access, Bindings, Serving};
use zirbana_placement::errors::IssuedValue;
use zirbana_placement::services::Instance;
use zirbana_service_manager::supervision::OnChange;

use crate::DeploymentError;
use crate::accounts::credentials::Secret;
use crate::accounts::requirements::unset;
use crate::development::addresses::Endpoint;
use crate::development::fixtures::{Connection, Connections};
use crate::services::serving;
use crate::state::record::Record;
use crate::state::sealed;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPPLIERS]

pub(crate) trait Suppliers {
    fn connection(&self, app: &App, key: &Key, property: Property) -> Result<Option<SecretString>, DeploymentError> {
        Err(DeploymentError::unsupplied(app.address(key).unwrap_or_else(|| (&app.id).into()).into(), property.member()))
    }

    fn machine(&self, machine: &Id<{ Kind::Machine }>) -> Result<String, DeploymentError> { Err(DeploymentError::unsupplied(Address::from(machine).into(), IssuedValue::Address)) }

    fn workload(&self, workload: &Address, property: Property) -> Result<String, DeploymentError> { Err(DeploymentError::unsupplied(workload.clone().into(), property.member())) }

    fn granted(&self, contract: &RecordedAddress, property: Property) -> Result<Option<SecretString>, DeploymentError> { Err(DeploymentError::unsupplied(contract.clone().into(), property.member())) }

    fn authorities(&self) -> BTreeMap<String, String> { BTreeMap::new() }
}

pub(crate) struct Unstarted;

impl Suppliers for Unstarted {}

#[derive(Clone, Copy)]
pub(crate) enum Reader {
    Container,
    Daemon,
    Program,
    Browser,
}

impl Reader {
    const fn values(self, connection: &Connection) -> &BTreeMap<Property, String> {
        match self {
            Self::Container => &connection.network,
            Self::Daemon | Self::Program | Self::Browser => &connection.loopback,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ConnectionSource<'held> {
    Servers(&'held [Instance], &'held Record),
    Lease(&'held Connections),
}

enum Connected<'held> {
    Servers { bindings: Bindings<'held, ServiceEngine>, stored: BTreeMap<Name, Serving<'held>> },
    Lease(&'held Connections, Reader),
}

pub(crate) struct LocalValues<'held> {
    pub values: Values<'held>,
    connected: Connected<'held>,
    access: Access<'held>,
    endpoints: BTreeMap<Address, Endpoint>,
    peers: BTreeMap<Address, (url::Host<String>, NonZero<u16>)>,
}

impl<'held> LocalValues<'held> {
    pub(crate) fn new(values: Values<'held>, reader: Reader, source: ConnectionSource<'held>, endpoints: BTreeMap<Address, Endpoint>) -> Self {
        let (proxy, connected) = match source {
            ConnectionSource::Servers(instances, record) => {
                let proxy = instances.iter().find(|instance| instance.category == ServiceKind::ReverseProxy).map(Instance::name);
                (proxy, Connected::Servers { bindings: Bindings::new(instances), stored: serving(record) })
            }
            ConnectionSource::Lease(connections) => (None, Connected::Lease(connections, reader)),
        };
        let reached = |peer: fn(&Endpoint) -> Option<(url::Host<String>, NonZero<u16>)>| {
            endpoints.iter().filter_map(|(workload, endpoint)| Some((workload.clone(), peer(endpoint)?))).collect::<BTreeMap<_, _>>()
        };
        let (access, peers) = match reader {
            Reader::Container => (
                Access::Bridge { proxy },
                reached(|endpoint| {
                    let (alias, port) = endpoint.network.rsplit_once(':')?;
                    Some((url::Host::Domain(alias.to_owned()), port.parse().ok()?))
                }),
            ),
            Reader::Daemon | Reader::Program => (Access::Loopback, reached(|endpoint| Some((url::Host::Ipv4(Ipv4Addr::LOCALHOST), NonZero::new(endpoint.host.port())?)))),
            Reader::Browser => (Access::Loopback, reached(|endpoint| Some((endpoint.url.host()?.to_owned(), NonZero::new(endpoint.host.port())?)))),
        };
        Self { values, connected, access, endpoints, peers }
    }

    pub(crate) fn app(&self, app: &App) -> Result<Vec<(VariableName, SecretString)>, DeploymentError> {
        match &self.connected {
            Connected::Servers { bindings, stored } => Ok(bindings.connect(self.values.view(), app, stored, self.access, &self.peers)?),
            Connected::Lease(..) => {
                let fields = app.connections().flat_map(|(key, connection)| connection.fields.into_iter().map(move |field| (key, field)));
                fields.filter_map(|(key, field)| self.connection(app, key, field.property).transpose().map(|value| Ok::<_, DeploymentError>((field.variable, value?)))).collect()
            }
        }
    }
}

impl Suppliers for LocalValues<'_> {
    fn connection(&self, app: &App, key: &Key, property: Property) -> Result<Option<SecretString>, DeploymentError> {
        match (&self.connected, app.resources.get(key)) {
            (Connected::Servers { bindings, stored }, _) => Ok(bindings.field(self.values.view(), app, (key, property), stored, self.access, &self.peers)?),
            (Connected::Lease(..), Some(request @ Request::Process(_))) => self.workload(&request.address(&app.id, key), property).map(|text| Some(text.into())),
            (Connected::Lease(connections, reader), _) => {
                let connection = connections.get(app.id.name(), key).ok_or(DeploymentError::Unresolved("a connection of a leased app"))?;
                Ok(reader.values(connection).get(&property).map(|value| value.as_str().into()))
            }
        }
    }

    fn machine(&self, _: &Id<{ Kind::Machine }>) -> Result<String, DeploymentError> {
        Ok(match self.access {
            Access::Bridge { .. } | Access::Private { .. } => HOST_ALIAS.to_owned(),
            Access::Loopback | Access::Host { .. } => Ipv4Addr::LOCALHOST.to_string(),
        })
    }

    fn workload(&self, workload: &Address, property: Property) -> Result<String, DeploymentError> {
        match property {
            Property::PublicUrl => self.endpoints.get(workload).map_or_else(|| Unstarted.workload(workload, property), |endpoint| Ok(endpoint.url.to_string())),
            _ => Ok(self.access.workload(self.values.view(), workload, property, &self.peers)?),
        }
    }
}

// --- [VALUES]

#[derive(Clone, Copy)]
pub(crate) struct Values<'held> {
    pub document: &'held Document,
    pub environment: Option<&'held Environment>,
    pub secrets: &'held BTreeMap<String, SecretString>,
}

enum Supply<'value> {
    Connection(&'value App, &'value Key),
    Granted(&'value RecordedAddress),
    Workload(&'value Address),
    Machine(Id<{ Kind::Machine }>),
    Secret(&'value VariableName),
    Text(Cow<'value, str>),
}

impl Supply<'_> {
    const fn is_pending(&self) -> bool {
        match self {
            Self::Connection(..) | Self::Granted(_) | Self::Workload(_) | Self::Machine(_) => true,
            Self::Secret(_) | Self::Text(_) => false,
        }
    }
}

impl<'held> Values<'held> {
    pub(crate) const fn view(self) -> View<'held> { View { document: self.document, environment: self.environment } }

    // --- [PROGRAMS]

    fn reading(self, address: Address, reads: impl Fn(Destination<'held>) -> bool) -> Program<'held> {
        let inputs = self.view().program(&address).map_or_default(|program| program.inputs);
        Program { owner: address, inputs: inputs.into_iter().filter(|input| reads(input.destination)).collect(), values: self, routes: OnceLock::new() }
    }

    pub(crate) fn process(self, app: &App, (name, _): (&Name, &Process)) -> Program<'held> { self.reading(Address::from(&app.id).child(Segment::Process(name.clone())), |_| true) }

    pub(crate) fn command(self, app: &App, process: Option<(&Name, &Process)>) -> Program<'held> {
        let owner = Address::from(&app.id).join(process.map(|(name, _)| Segment::Process(name.clone())));
        self.reading(owner, |destination| !matches!(destination, Destination::File(..)))
    }

    pub(crate) fn environment(self, app: &App, (name, _): (&Name, &Process)) -> Program<'held> {
        self.reading(Address::from(&app.id).child(Segment::Process(name.clone())), |destination| !matches!(destination, Destination::Setting(..) | Destination::Connection(..)))
    }

    pub(crate) fn build(self, app: &App) -> [Program<'held>; 2] {
        let artifacts = Address::from(&app.id).child(Segment::Artifacts);
        [self.reading(artifacts.clone(), |destination| matches!(destination, Destination::Argument(_))), self.reading(artifacts, |destination| matches!(destination, Destination::Mount(..)))]
    }

    pub(crate) fn is_bound<K, S, O>(self, daemon: &Daemon<K, S, O>) -> bool { !daemon.after.is_empty() || self.daemon(daemon).is_deferred() }

    pub(crate) fn reader(self, app: &App) -> Program<'held> { self.reading(Address::from(&app.id), |destination| matches!(destination, Destination::Setting(..) | Destination::Connection(..))) }

    pub(crate) fn endpoint(self, app: &App, key: &Key, suppliers: &dyn Suppliers) -> Result<BTreeMap<Property, SecretString>, DeploymentError> {
        let connections = self.reading(Address::from(&app.id), |destination| matches!(destination, Destination::Connection(_, request, _) if request == key));
        let program = Program { owner: app.address(key).unwrap_or_else(|| (&app.id).into()), ..connections };
        let fields = program.inputs.iter().filter_map(|input| {
            let Destination::Connection(_, _, property) = input.destination else { return None };
            Some(program.read(input, suppliers, |read| Ok(variable(&input.content, &read)?.map(|text| (property, SecretString::from(text))))))
        });
        Ok(DeploymentError::collected(fields)?.into_iter().flatten().collect())
    }

    pub(crate) fn container<K, O, I>(self, container: &Container<K, O, I>) -> Program<'held> { self.reading(Address::from(&container.id), |_| true) }

    pub(crate) fn daemon<K, S, O>(self, daemon: &Daemon<K, S, O>) -> Program<'held> { self.reading(Address::from(&daemon.id), |_| true) }

    pub(crate) fn programs(self) -> impl Iterator<Item = Program<'held>> {
        self.view().running().map(move |program| Program { owner: program.address, inputs: program.inputs, values: self, routes: OnceLock::new() })
    }

    // --- [SOURCES]

    fn secret(self, name: &VariableName) -> Option<&'held str> { self.secrets.get(name.as_ref()).map(ExposeSecret::expose_secret) }
}

// --- [PROGRAMS]

#[derive(Default)]
pub(crate) struct Inputs {
    pub variables: BTreeMap<String, SecretString>,
    pub files: Vec<FileInput>,
}

pub(crate) struct FileInput {
    pub path: String,
    pub owner: Option<FileOwner>,
    pub mode: u32,
    pub change: OnChange,
    pub content: SecretSlice<u8>,
}

impl FileInput {
    fn authority((path, certificate): (String, String)) -> Self {
        Self { path, owner: "0:0".parse().ok(), mode: FileMode::PUBLIC.bits(), change: OnChange::Restart, content: certificate.into_bytes().into() }
    }
}

pub(crate) struct Program<'held> {
    owner: Address,
    inputs: Vec<Input<'held>>,
    values: Values<'held>,
    routes: OnceLock<Vec<Addressed>>,
}

impl<'held> Program<'held> {
    pub(crate) const fn owner(&self) -> &Address { &self.owner }

    pub(crate) fn inputs(&self) -> &[Input<'held>] { &self.inputs }

    pub(crate) fn fields(&self) -> impl Iterator<Item = Field<'held>> { self.inputs.iter().flat_map(|input| input.content.fields()) }

    pub(crate) fn connections(&self) -> impl Iterator<Item = (&'held App, &'held Key)> {
        self.fields().filter_map(|field| if let Supplier::Connection { app, key, .. } = field.supplier { Some((app, key)) } else { None })
    }

    pub(crate) fn requirements(&self) -> impl Iterator<Item = (Secret, Subject)> {
        self.inputs.iter().flat_map(|input| {
            let subject = Subject::from(input.destination.subject().unwrap_or_else(|| self.owner.clone()));
            input.content.secrets().map(move |name| (Secret::Named(name.clone()), subject.clone()))
        })
    }

    pub(crate) fn pending(&self) -> impl Iterator<Item = Destination<'held>> { self.inputs.iter().filter(|input| self.is_pending(input)).map(|input| input.destination) }

    #[must_use]
    pub(crate) fn without<Value>(mut self, supplied: &BTreeMap<String, Value>) -> Self {
        self.inputs.retain(|input| !supplied.contains_key(&input.name()));
        self
    }

    #[must_use]
    pub(crate) fn settled(self) -> Self {
        let inputs = self.inputs.iter().filter(|input| !self.is_pending(input)).cloned().collect();
        Self { inputs, ..self }
    }

    pub(crate) fn is_deferred(&self) -> bool { self.pending().next().is_some() }

    fn is_pending(&self, input: &Input<'held>) -> bool { input.content.sources().any(|(_, source)| self.supply(source).is_ok_and(|supply| supply.is_pending())) }

    pub(crate) fn unavailable(&self) -> Vec<Refusal> {
        let read = |at: &Site, source: &Source<'held>| -> Result<Option<String>, Option<Refusal>> {
            let known = self.known(source).map_err(|reason| Some(at.clone().refuse(reason)))?;
            known.map(Some).ok_or(None)
        };
        let refused = self.inputs.iter().flat_map(|input| input.content.sources().filter_map(|(at, source)| read(at, source).err()).chain(bytes(input, &read).err()).flatten());
        refused.unique().collect()
    }

    pub(crate) fn resolve(&self, suppliers: &dyn Suppliers) -> Result<Inputs, DeploymentError> {
        let resolved = self.inputs.iter().map(|input| {
            self.read(input, suppliers, |read| {
                Ok(match input.destination {
                    Destination::File(path, file) => Either::Right(input.content.bytes(&read)?.map(|content| FileInput {
                        path: path.to_owned(),
                        owner: file.owner.clone(),
                        mode: mode(&input.content, file),
                        change: file.change,
                        content: content.into(),
                    })),
                    Destination::Setting(..) | Destination::Connection(..) | Destination::Variable(_) | Destination::Argument(_) | Destination::Mount(..) =>
                        Either::Left(variable(&input.content, &read)?.map(|text| (input.name(), SecretString::from(text)))),
                })
            })
        });
        let (variables, files): (Vec<_>, Vec<_>) = DeploymentError::collected(resolved)?.into_iter().partition_map(convert::identity);
        let authorities = suppliers.authorities().into_iter().map(FileInput::authority);
        Ok(Inputs { variables: variables.into_iter().flatten().collect(), files: authorities.chain(files.into_iter().flatten()).collect() })
    }

    pub(crate) fn content(&self, input: &Input<'held>, suppliers: &dyn Suppliers) -> Result<Option<SecretSlice<u8>>, DeploymentError> {
        self.read(input, suppliers, |read| Ok(bytes(input, &read)?.map(SecretSlice::from)))
    }

    pub(crate) fn contents(&self, suppliers: &dyn Suppliers) -> Result<BTreeMap<String, SecretSlice<u8>>, DeploymentError> {
        let read = self.inputs.iter().map(|input| self.content(input, suppliers).map(|content| content.map(|content| (input.name(), content))));
        Ok(DeploymentError::collected(read)?.into_iter().flatten().collect())
    }

    // --- [SOURCES]

    fn is_bound_to(&self, contract: &RecordedAddress) -> bool {
        let app = self.owner.root().try_as_app_ref().and_then(|name| self.values.document.app(name));
        app.is_some_and(|app| app.resources.keys().any(|key| matches!(self.values.view().binding(app, key), Some((_, Binding::Granted(bound))) if bound == contract)))
    }

    fn supply<'value>(&'value self, source: &'value Source<'held>) -> Result<Supply<'value>, String> {
        let (owner, Values { document, environment, .. }) = (&self.owner, self.values);
        let addressed = || self.routes.get_or_init(|| environment.map_or_default(|named| named.addressed_routes(&document.apps).0.into_iter().map(|(_, route)| route).collect()));
        let field = match source {
            Source::Secret(name) => return Ok(Supply::Secret(name)),
            Source::Literal(literal) => return Ok(Supply::Text(literal.to_string().into())),
            Source::Field(field) => field,
        };
        self.values.view().available(field.supplier)?;
        match (field.supplier, field.output.field) {
            (Supplier::Connection { app, key, request }, property) if owner.kind() == Kind::Artifacts => {
                let supplier = request.address(&app.id, key);
                Err(format!("needs `{}` of `{supplier}`, which its server issues after images are built. Mount a `secret` that holds what the build needs", property.member()))
            }
            (Supplier::Connection { app, key, .. }, _) => Ok(Supply::Connection(app, key)),
            (Supplier::Process(address) | Supplier::Container(address), Property::PublicUrl) => {
                let Some(named) = environment else { return Ok(Supply::Workload(address)) };
                let answering = addressed().iter().filter(|route| route.route.visibility == Visibility::Public && route.route.target.declared() == Some(address));
                let urls = answering.map(|route| [public_url(named, route), route.route.path.as_ref().map_or_default(ToString::to_string)].concat()).collect_vec();
                urls.iter().exactly_one().map(|url| Supply::Text(url.clone().into())).map_err(|_| match urls.as_slice() {
                    [] => format!("needs the public URL of `{address}`, which no public route reaches"),
                    several => format!("needs one public URL of `{address}`, which answers at {}. Name the route", several.iter().join(" and ")),
                })
            }
            (Supplier::Process(address), _) => {
                let reference = ProcessReference::try_from(address).map_err(|invalid| invalid.to_string())?;
                let has_port = || document.app(reference.app.name()).and_then(|app| app.process(&reference.process)).is_some_and(|process| process.port.is_some());
                let is_routed = || addressed().iter().any(|route| route.route.target.declared() == Some(address));
                let is_reached = |named: &Environment| owner.kind() != Kind::Daemon || !named.preview && has_port() && !is_routed();
                environment.is_none_or(is_reached).then_some(Supply::Workload(address)).ok_or_else(|| format!("needs `{address}` on a fixed host port, which it does not publish"))
            }
            (Supplier::Container(address), _) if owner.kind() == Kind::Daemon && environment.is_some() => Err(format!("needs `{address}`, whose port is open to containers alone")),
            (Supplier::Container(address), _) => Ok(Supply::Workload(address)),
            (Supplier::Route(address), property) => {
                let stated = address.root().try_as_route_ref();
                let domain = stated.map(|domain| environment.and_then(|named| named.preview_routes.get(domain)).unwrap_or(domain));
                let route = addressed().iter().find(|route| Some(&route.address.fqdn) == domain);
                let supplied = route.zip(environment).map(|(route, named)| if property == Property::Host { route.address.fqdn.to_string() } else { public_url(named, route) });
                supplied.map(|text| Supply::Text(text.into())).ok_or_else(|| format!("needs {property} of `{address}`, which this environment does not answer"))
            }
            (Supplier::Machine(_), _) if environment.is_none() && owner.kind() == Kind::Artifacts => Err("needs a server on this computer, which an image build does not reach".to_owned()),
            (Supplier::Machine(address), _) => Id::try_from(address).map(Supply::Machine).map_err(|invalid| invalid.to_string()),
            (Supplier::Granted(contract), property) if owner.kind() == Kind::Artifacts =>
                Err(format!("needs `{}` of `{contract}`, which its backend issues after images are built. Mount a `secret` that holds what the build needs", property.member())),
            (Supplier::Granted(contract), _) => self
                .is_bound_to(contract)
                .then_some(Supply::Granted(contract))
                .ok_or_else(|| format!("needs `{contract}`, which an app alone can read, through a request it binds to it with `granted`")),
        }
    }

    fn supplied(&self, at: &Site, source: &Source<'held>, suppliers: &dyn Suppliers) -> Result<Option<String>, DeploymentError> {
        let supply = self.supply(source).map_err(|reason| at.clone().refuse(reason))?;
        let property = if let Source::Field(field) = source { field.output.field } else { Property::Value };
        let supplied = match supply {
            Supply::Connection(app, key) => suppliers.connection(app, key, property).map(|value| value.map(|value| value.expose_secret().to_owned())),
            Supply::Granted(contract) => suppliers.granted(contract, property).map(|value| value.map(|value| value.expose_secret().to_owned())),
            Supply::Workload(workload) => suppliers.workload(workload, property).map(Some),
            Supply::Machine(machine) => suppliers.machine(&machine).map(Some),
            Supply::Secret(name) => self.values.secret(name).map(|secret| Some(secret.to_owned())).ok_or_else(|| unset(&Secret::Named(name.clone()), self.owner.clone().into()).into()),
            Supply::Text(text) => Ok(Some(text.into_owned())),
        };
        supplied.map_err(|error| match error {
            DeploymentError::Unsupplied(_) if self.owner.kind() == Kind::Artifacts => at.clone().refuse(format!("{error}, and images are built before an apply issues it")).into(),
            error => error,
        })
    }

    fn read<T>(
        &self,
        input: &Input<'held>,
        suppliers: &dyn Suppliers,
        render: impl FnOnce(&dyn Fn(&Site, &Source<'held>) -> Result<Option<String>, DeploymentError>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let read = |at: &Site, source: &Source<'held>| self.supplied(at, source, suppliers);
        DeploymentError::collected(input.content.sources().map(|(at, source)| read(at, source)))?;
        render(&read)
    }

    fn known(&self, source: &Source<'held>) -> Result<Option<String>, String> {
        self.supply(source).map(|supply| match supply {
            Supply::Connection(..) | Supply::Granted(_) | Supply::Workload(_) | Supply::Machine(_) => None,
            Supply::Text(text) => Some(text.into_owned()),
            Supply::Secret(name) => self.values.secret(name).map(str::to_owned),
        })
    }

    pub(crate) fn specification(&self, key: &SecretString) -> Result<Value, serde_json::Error> {
        let read = |input: &Input<'held>| (input.content.to_string(), input.content.sources().map(|(_, source)| self.known(source)).collect_vec());
        let (files, variables): (Vec<_>, Vec<_>) = self.inputs.iter().partition_map(|input| match input.destination {
            Destination::File(path, file) => Either::Left((path, input, file)),
            Destination::Setting(..) | Destination::Connection(..) | Destination::Variable(_) | Destination::Argument(_) | Destination::Mount(..) => Either::Right(input),
        });
        let files = files.into_iter().map(|(path, input, file)| {
            let identity = sealed(key, &(&file.owner, mode(&input.content, file), file.change, read(input)))?;
            Ok::<_, serde_json::Error>((path, json!({ "source": input.content.to_string(), "identity": identity })))
        });
        let sources = variables.iter().filter(|input| !matches!(input.destination, Destination::Setting(..) | Destination::Connection(..))).map(|input| (input.name(), input.content.to_string()));
        let environment = variables.iter().map(|input| (input.name(), read(input))).collect::<BTreeMap<_, _>>();
        let environment = environment.first_key_value().map(|_| sealed(key, &environment)).transpose()?;
        Ok(json!({ "environment": environment, "valueSources": sources.collect::<BTreeMap<_, _>>(), "files": files.collect::<Result<BTreeMap<_, _>, _>>()? }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INPUTS]

fn mode(content: &Content<'_>, file: &ProgramFile) -> u32 { file.mode.unwrap_or(if content.is_public() { FileMode::PUBLIC } else { FileMode::PRIVATE }).bits() }

fn bytes<'held, E: From<Refusal>>(input: &Input<'held>, read: &impl Fn(&Site, &Source<'held>) -> Result<Option<String>, E>) -> Result<Option<Vec<u8>>, E> {
    match input.destination {
        Destination::File(..) | Destination::Mount(App { source: source::Source::Dockerfile(_), .. }, _) => input.content.bytes(read),
        Destination::Setting(..) | Destination::Connection(..) | Destination::Variable(_) | Destination::Argument(_) | Destination::Mount(..) =>
            Ok(variable(&input.content, read)?.map(String::into_bytes)),
    }
}

fn variable<'held, E: From<Refusal>>(content: &Content<'held>, read: &impl Fn(&Site, &Source<'held>) -> Result<Option<String>, E>) -> Result<Option<String>, E> {
    let text = content.text(read)?;
    let is_text = text.as_ref().is_none_or(|text| !text.contains('\0'));
    is_text.then_some(text).ok_or_else(|| content.at.clone().refuse("the resolved text holds a NUL character").into())
}

// --- [ADDRESSES]

pub(crate) fn public_url(environment: &Environment, route: &Addressed) -> String {
    let scheme = match (&route.route.edge, environment.ingress.as_ref().and_then(|ingress| ingress.certificates.as_ref())) {
        (None, None) => Scheme::HTTP,
        _ => Scheme::HTTPS,
    };
    format!("{scheme}://{}", route.address.fqdn)
}

pub(crate) fn plain_variables(values: BTreeMap<String, SecretString>) -> BTreeMap<String, String> { values.into_iter().map(|(name, value)| (name, value.expose_secret().to_owned())).collect() }
