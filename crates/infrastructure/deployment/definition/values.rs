use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::{convert, num::NonZero, ops::Deref};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use url::Url;
use zirbana::app::App;
use zirbana::app::source;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::declaration::Lookup;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::file::{FileMode, FileOwner, ProgramFile};
use zirbana::literal;
use zirbana::names::{Hostname, Key, Name, VariableName};
use zirbana::overrides::EndpointAuthority;
use zirbana::program::{Destination, Input};
use zirbana::reference::{Address, Id, Kind, LOCAL, ProcessReference, RecordedAddress, Segment};
use zirbana::resource::connection::Property;
use zirbana::values::{Content, Field, Source, Supplier, View};
use zirbana_docker::SharedNetwork;
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_placement::IssuedValue;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings, CONTAINER_AUTHORITIES, Servers};
use zirbana_placement::services::Instance;
use zirbana_reachability::paths::{self, Socket, Transport};
use zirbana_service_manager::supervision::OnChange;

use crate::DeploymentError;
use crate::accounts::credentials::Secret;
use crate::accounts::requirements::unset;
use crate::errors::Unsupplied;
use crate::services::local_servers;
use crate::state::record::Record;
use crate::state::sealed;
use crate::state::work::workloads;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPPLIERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub url: Url,
    pub host: SocketAddr,
    pub network: String,
}

pub(crate) enum Issuer<'value> {
    Connection(&'value App, &'value Key),
    Granted(&'value RecordedAddress),
    Machine(Id<{ Kind::Machine }>),
    Workload(&'value Address),
}

impl Issuer<'_> {
    fn unsupplied(&self, property: Property) -> DeploymentError {
        let address = match self {
            Self::Machine(machine) => return DeploymentError::unsupplied(Address::from(machine).into(), IssuedValue::Address),
            Self::Connection(app, key) => app.address(key).unwrap_or_else(|| (&app.id).into()).into(),
            Self::Granted(contract) => RecordedAddress::clone(contract).into(),
            Self::Workload(workload) => Address::clone(workload).into(),
        };
        DeploymentError::unsupplied(address, property.member())
    }
}

pub(crate) trait Suppliers {
    fn value(&self, issuer: &Issuer<'_>, property: Property) -> Result<Option<SecretString>, DeploymentError> { Err(issuer.unsupplied(property)) }

    fn connections(&self, _: &App) -> Result<Vec<(VariableName, SecretString)>, DeploymentError> { Ok(Vec::new()) }

    fn authorities(&self) -> &str { CONTAINER_AUTHORITIES }

    fn certificates(&self) -> BTreeMap<String, String> { BTreeMap::new() }

    fn shared_inputs(&self) -> Inputs { Inputs::default() }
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
    fn socket(self, endpoint: &Endpoint) -> Option<Socket> {
        match self {
            Self::Container => {
                let (alias, port) = endpoint.network.rsplit_once(':')?;
                Some(Socket { host: url::Host::Domain(alias.to_owned()), port: port.parse().ok()? })
            }
            Self::Daemon | Self::Program => Some(Socket { host: url::Host::Ipv4(Ipv4Addr::LOCALHOST), port: NonZero::new(endpoint.host.port())? }),
            Self::Browser => Some(Socket { host: endpoint.url.host()?.to_owned(), port: NonZero::new(endpoint.host.port())? }),
        }
    }
}

pub(crate) struct LocalValues<'held> {
    pub values: Values<'held>,
    apps: &'held [App],
    reader: Reader,
    bindings: Bindings<'held, ServiceEngine>,
    servers: Servers<'held>,
    endpoints: BTreeMap<Address, Endpoint>,
}

impl<'held> LocalValues<'held> {
    pub(crate) fn new(values: Values<'held>, reader: Reader, apps: &'held [App], instances: &'held [Instance], record: &'held Record, endpoints: BTreeMap<Address, Endpoint>) -> Self {
        let binding = match reader {
            Reader::Container => paths::Binding::Bridge { projects: BTreeSet::new() },
            Reader::Daemon | Reader::Program | Reader::Browser => paths::Binding::Loopback,
        };
        let services = local_servers(instances, record, &binding);
        let running = endpoints.iter().filter_map(|(workload, endpoint)| Some((workload.clone(), reader.socket(endpoint)?)));
        let named = values.named().filter(|_| matches!(reader, Reader::Container));
        let workloads = named.chain(running).map(|(workload, socket)| (workload, paths::Endpoint { transport: Transport::Plain, server_name: None, socket: Some(socket) })).collect();
        Self { values, apps, reader, bindings: Bindings::new(instances), servers: Servers { services, workloads, .. }, endpoints }
    }

    pub(crate) fn trusting(self, authorities: String) -> Self { Self { servers: Servers { authorities: authorities.into(), ..self.servers }, ..self } }

    fn requested(&self, app: &App) -> Result<&'held App, DeploymentError> { Ok(self.apps.require(&app.id)?) }

    pub(crate) fn connection(&self, app: &App, key: &Key) -> Result<Option<(&'held Name, BTreeMap<Property, String>)>, DeploymentError> {
        let app = self.requested(app)?;
        let binding = self.bindings.get(self.values.view, app, key)?;
        let (Some(bound @ Binding::Service(service)), Some(connection)) = (&binding, app.connection(key)) else { return Ok(None) };
        let values = connection.interface.properties().iter().filter_map(|&property| {
            let value = self.servers.value(app, bound, property).transpose()?;
            Some(value.map(|value| (property, value.expose_secret().to_owned())))
        });
        Ok(Some((service.instance.name(), values.collect::<Result<_, _>>()?)))
    }
}

impl Suppliers for LocalValues<'_> {
    fn connections(&self, app: &App) -> Result<Vec<(VariableName, SecretString)>, DeploymentError> { Ok(self.bindings.connect(self.values.view, self.requested(app)?, &self.servers)?) }

    fn value(&self, issuer: &Issuer<'_>, property: Property) -> Result<Option<SecretString>, DeploymentError> {
        match issuer {
            Issuer::Connection(app, key) => Ok(self.bindings.field(self.values.view, self.requested(app)?, (key, property), &self.servers)?),
            Issuer::Machine(_) => Ok(Some(match self.reader {
                Reader::Container => HOST_ALIAS.into(),
                Reader::Daemon | Reader::Program | Reader::Browser => Ipv4Addr::LOCALHOST.to_string().into(),
            })),
            Issuer::Workload(workload) if property == Property::PublicUrl => {
                let endpoint = self.endpoints.get(*workload).ok_or_else(|| issuer.unsupplied(property))?;
                Ok(Some(endpoint.url.as_str().into()))
            }
            Issuer::Workload(workload) => Ok(self.servers.workload(workload, property)?.map(SecretString::from)),
            Issuer::Granted(_) => Err(issuer.unsupplied(property)),
        }
    }

    fn authorities(&self) -> &str { &self.servers.authorities }

    fn certificates(&self) -> BTreeMap<String, String> { self.servers.certificates() }
}

// --- [VALUES]

#[derive(Clone, Copy)]
pub(crate) struct Values<'held> {
    pub view: &'held View<'held>,
    pub secrets: &'held BTreeMap<String, SecretString>,
}

impl<'held> Deref for Values<'held> {
    type Target = View<'held>;

    fn deref(&self) -> &View<'held> { self.view }
}

enum Supply<'value> {
    Issued(Issuer<'value>, Property),
    Authority(&'value App, &'value Key),
    Secret(&'value VariableName),
    Text(Cow<'value, str>),
}

impl<'held> Values<'held> {
    fn named(self) -> impl Iterator<Item = (Address, Socket)> {
        let processes = self.document.apps.iter().flat_map(|app| app.processes().map(move |(name, process)| (app, ProcessReference { app: app.id.clone(), process: name.clone() }, process)));
        let processes = processes.filter_map(|(app, reference, process)| Some((Address::from(&reference), reference.hostname().to_string(), app.serving_port(process)?)));
        let containers = self.environment.containers.iter().filter_map(|container| Some((Address::from(&container.id), container.id.name().to_string(), container.port?)));
        processes.chain(containers).map(|(workload, hostname, port)| (workload, Socket { host: url::Host::Domain(hostname), port }))
    }

    // --- [PROGRAMS]

    fn reading(self, address: Address, reads: impl Fn(Destination<'held>) -> bool) -> Program<'held> {
        let inputs = self.view.program(&address).map_or_default(|program| program.inputs);
        Program { owner: address, inputs: inputs.into_iter().filter(|input| reads(input.destination)).collect(), values: self }
    }

    pub(crate) fn process(self, app: &App, name: &Name) -> Program<'held> { self.reading(Address::from(&app.id).child(Segment::Process(name.clone())), |_| true) }

    pub(crate) fn command(self, app: &App, process: Option<&Name>) -> Program<'held> {
        self.reading(Address::from(&app.id).join(process.cloned().map(Segment::Process)), |destination| !matches!(destination, Destination::File(..)))
    }

    pub(crate) fn environment(self, app: &App, name: &Name) -> Program<'held> { self.reading(Address::from(&app.id).child(Segment::Process(name.clone())), |destination| !destination.is_typed()) }

    pub(crate) fn build(self, app: &App) -> [Program<'held>; 2] {
        let artifacts = Address::from(&app.id).child(Segment::Artifacts);
        [self.reading(artifacts.clone(), |destination| matches!(destination, Destination::Argument(_))), self.reading(artifacts, |destination| matches!(destination, Destination::Mount(..)))]
    }

    pub(crate) fn is_bound<S, O>(self, daemon: &Daemon<S, O>) -> bool { !daemon.after.is_empty() || self.daemon(daemon).is_deferred() }

    pub(crate) fn reader(self, app: &App) -> Program<'held> { self.reading(Address::from(&app.id), Destination::is_typed) }

    pub(crate) fn endpoint(self, app: &App, key: &Key, suppliers: &dyn Suppliers) -> Result<(BTreeMap<Property, SecretString>, BTreeMap<String, String>), DeploymentError> {
        let connections = self.reading(Address::from(&app.id), |destination| matches!(destination, Destination::Connection(_, request, _) if request == key));
        let program = Program { owner: app.address(key).unwrap_or_else(|| (&app.id).into()), ..connections };
        let fields = program.inputs.iter().filter_map(|input| {
            let Destination::Connection(_, _, property) = input.destination else { return None };
            Some(program.read(input, suppliers, |read| Ok(variable(&input.content, &read)?.map(|text| (property, SecretString::from(text))))))
        });
        Ok((DeploymentError::collected(fields.flatten_ok())?, program.certificates(suppliers)?))
    }

    pub(crate) fn container<O, I>(self, container: &Container<O, I>) -> Program<'held> { self.reading(Address::from(&container.id), |_| true) }

    pub(crate) fn daemon<S, O>(self, daemon: &Daemon<S, O>) -> Program<'held> { self.reading(Address::from(&daemon.id), |_| true) }

    pub(crate) fn programs(self) -> impl Iterator<Item = Program<'held>> { self.view.running().map(move |program| Program { owner: program.address, inputs: program.inputs, values: self }) }

    // --- [SOURCES]

    fn secret(self, name: &VariableName) -> Option<&'held str> { self.secrets.get(name.as_ref()).map(ExposeSecret::expose_secret) }
}

// --- [PROGRAMS]

#[derive(Default)]
pub(crate) struct Inputs {
    pub variables: BTreeMap<String, SecretString>,
    pub files: Vec<FileInput>,
    pub networks: BTreeSet<SharedNetwork>,
    pub hosts: BTreeSet<(Hostname, IpAddr)>,
}

pub(crate) struct FileInput {
    pub path: String,
    pub owner: Option<FileOwner>,
    pub mode: u32,
    pub change: OnChange,
    pub content: SecretSlice<u8>,
}

pub(crate) struct Program<'held> {
    owner: Address,
    inputs: Vec<Input<'held>>,
    values: Values<'held>,
}

impl<'held> Program<'held> {
    pub(crate) const fn owner(&self) -> &Address { &self.owner }

    pub(crate) fn inputs(&self) -> &[Input<'held>] { &self.inputs }

    pub(crate) fn fields(&self) -> impl Iterator<Item = Field<'held>> { self.inputs.iter().flat_map(|input| input.content.fields()) }

    pub(crate) fn connections(&self) -> impl Iterator<Item = (&'held App, &'held Key)> {
        self.fields().filter_map(|field| if let Supplier::Connection { app, key, .. } = field.supplier { Some((app, key)) } else { None })
    }

    pub(crate) fn authorities(&self) -> impl Iterator<Item = &EndpointAuthority<'held>> { self.inputs.iter().flat_map(|input| input.content.authorities()) }

    pub(crate) fn requirements(&self) -> impl Iterator<Item = (Secret, Subject)> {
        self.inputs.iter().flat_map(|input| {
            let subject = Subject::from(input.destination.subject().unwrap_or_else(|| self.owner.clone()));
            input.content.secrets().map(move |name| (Secret::Named(name.clone()), subject.clone()))
        })
    }

    pub(crate) fn pending(&self) -> impl Iterator<Item = Destination<'held>> { self.inputs.iter().filter(|input| self.is_pending(input)).map(|input| input.destination) }

    pub(crate) fn without<Value>(mut self, supplied: &BTreeMap<String, Value>) -> Self {
        self.inputs.retain(|input| !supplied.contains_key(&input.name()));
        self
    }

    pub(crate) fn settled(self) -> Self {
        let inputs = self.inputs.iter().filter(|input| !self.is_pending(input)).cloned().collect();
        Self { inputs, ..self }
    }

    pub(crate) fn is_deferred(&self) -> bool { self.pending().next().is_some() }

    fn is_pending(&self, input: &Input<'held>) -> bool {
        input.content.authorities().next().is_some() || input.content.sources().any(|(_, source)| matches!(self.supply(source), Ok(Supply::Issued(..) | Supply::Authority(..))))
    }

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
                Ok(match input.destination.try_as_file() {
                    Some((path, file)) => Either::Right(input.content.bytes(&read)?.map(|content| FileInput {
                        path: path.to_owned(),
                        owner: file.owner.clone(),
                        mode: mode(&input.content, file),
                        change: file.change,
                        content: content.into(),
                    })),
                    None => Either::Left(variable(&input.content, &read)?.map(|text| (input.name(), SecretString::from(text)))),
                })
            })
        });
        let (variables, files): (Vec<_>, Vec<_>) = DeploymentError::collected::<_, Vec<_>>(resolved)?.into_iter().partition_map(convert::identity);
        let certificates = suppliers.certificates().into_iter().chain(self.certificates(suppliers)?).collect::<BTreeMap<_, _>>();
        let public =
            |(path, certificate): (String, String)| FileInput { path, owner: "0:0".parse().ok(), mode: FileMode::PUBLIC.bits(), change: OnChange::Restart, content: certificate.into_bytes().into() };
        let files = certificates.into_iter().map(public).chain(files.into_iter().flatten()).collect();
        let shared = suppliers.shared_inputs();
        Ok(Inputs { variables: shared.variables.into_iter().chain(variables.into_iter().flatten()).collect(), files, ..shared })
    }

    pub(crate) fn certificates(&self, suppliers: &dyn Suppliers) -> Result<BTreeMap<String, String>, DeploymentError> {
        let read = |at: &Site, source: &Source<'held>| self.supplied(at, source, suppliers);
        let certificates = self.authorities().filter_map(|authority| {
            let certificate = authority.text(&read).transpose()?;
            Some(certificate.map(|certificate| (authority_path(suppliers.authorities(), authority.app, authority.key), certificate)))
        });
        certificates.collect()
    }

    pub(crate) fn content(&self, input: &Input<'held>, suppliers: &dyn Suppliers) -> Result<Option<SecretSlice<u8>>, DeploymentError> {
        self.read(input, suppliers, |read| Ok(bytes(input, &read)?.map(SecretSlice::from)))
    }

    pub(crate) fn contents(&self, suppliers: &dyn Suppliers) -> Result<BTreeMap<String, SecretSlice<u8>>, DeploymentError> {
        let read = self.inputs.iter().map(|input| self.content(input, suppliers).map(|content| content.map(|content| (input.name(), content))));
        DeploymentError::collected(read.flatten_ok())
    }

    // --- [SOURCES]

    fn supply<'value>(&'value self, source: &'value Source<'held>) -> Result<Supply<'value>, String> {
        let (owner, view) = (&self.owner, self.values.view);
        let (document, environment) = (view.document, view.environment);
        let field = match source {
            Source::Authority(app, key) if owner.kind() == Kind::Artifacts =>
                return Err(format!("needs the certificate authority of `{key}` of `{}` in a file, which no image build has. Mount a `secret` that holds what the build needs", app.id)),
            Source::Authority(app, key) => return Ok(Supply::Authority(app, key)),
            Source::Secret(name) => return Ok(Supply::Secret(name)),
            Source::Literal(literal) => return Ok(Supply::Text(literal.to_string().into())),
            Source::Field(field) => field,
        };
        let issued = |issuer| Supply::Issued(issuer, field.output.field);
        view.available(field.supplier)?;
        match (field.supplier, field.output.field) {
            (Supplier::Connection { app, key, request }, property) if owner.kind() == Kind::Artifacts => {
                let supplier = request.address(&app.id, key);
                Err(format!("needs `{}` of `{supplier}`, which its server issues after images are built. Mount a `secret` that holds what the build needs", property.member()))
            }
            (Supplier::Connection { app, key, .. }, _) => Ok(issued(Issuer::Connection(app, key))),
            (Supplier::Process(address) | Supplier::Container(address), Property::PublicUrl) if !environment.is_local() => view.public_url(address).map(|url| Supply::Text(url.into())),
            (Supplier::Process(address) | Supplier::Container(address), _) if environment.is_local() || owner.kind() != Kind::Daemon => Ok(issued(Issuer::Workload(address))),
            (Supplier::Container(address), _) => Err(format!("needs `{address}`, whose port is open to containers alone")),
            (Supplier::Process(address), _) => {
                let reference = ProcessReference::try_from(address).map_err(|invalid| invalid.to_string())?;
                let has_port = document.process(&reference).is_some_and(|process| process.port.is_some());
                let is_published = has_port && !environment.preview && !view.routes().any(|route| route.route.target.declared() == Some(address));
                is_published.then_some(issued(Issuer::Workload(address))).ok_or_else(|| format!("needs `{address}` on a fixed host port, which it does not publish"))
            }
            (Supplier::Route(address), property) => {
                let stated = address.root().try_as_route_ref();
                let domain = stated.map(|domain| environment.preview_routes.get(domain).unwrap_or(domain));
                let route = view.routes().filter(|route| Some(&route.hostname) == domain).min_by_key(|route| route.route.visibility);
                let supplied = route.map(|route| if property == Property::Host { Ok(route.hostname.to_string()) } else { view.url(route) });
                supplied.transpose()?.map(|text| Supply::Text(text.into())).ok_or_else(|| format!("needs {property} of `{address}`, which this environment does not answer"))
            }
            (Supplier::Computer, _) if owner.kind() == Kind::Artifacts => Err("needs a server on this computer, which an image build does not reach".to_owned()),
            (Supplier::Computer, _) => Ok(issued(Issuer::Machine(literal!(Id<Machine>, LOCAL)))),
            (Supplier::Machine(address), _) => Id::try_from(address).map(|machine| issued(Issuer::Machine(machine))).map_err(|invalid| invalid.to_string()),
            (Supplier::Granted(contract), property) if owner.kind() == Kind::Artifacts && !field.encoding.is_public() =>
                Err(format!("needs `{}` of `{contract}`, which its backend issues after images are built. Mount a `secret` that holds what the build needs", property.member())),
            (Supplier::Granted(contract), _) => Ok(issued(Issuer::Granted(contract))),
        }
    }

    fn supplied(&self, at: &Site, source: &Source<'held>, suppliers: &dyn Suppliers) -> Result<Option<String>, DeploymentError> {
        let supply = self.supply(source).map_err(|reason| at.clone().refuse(reason))?;
        let supplied = match supply {
            Supply::Issued(issuer, property) => suppliers.value(&issuer, property).map(|value| value.map(|value| value.expose_secret().to_owned())),
            Supply::Authority(app, key) => Ok(Some(authority_path(suppliers.authorities(), app, key))),
            Supply::Secret(name) => self.values.secret(name).map(|secret| Some(secret.to_owned())).ok_or_else(|| unset(&Secret::Named(name.clone()), self.owner.clone().into()).into()),
            Supply::Text(text) => Ok(Some(text.into_owned())),
        };
        supplied.map_err(|error| match error.only::<Unsupplied>() {
            Some(_) if self.owner.kind() == Kind::Artifacts => at.clone().refuse(format!("{error}, and images are built before an apply issues it")).into(),
            Some(_) | None => error,
        })
    }

    fn read<T>(
        &self,
        input: &Input<'held>,
        suppliers: &dyn Suppliers,
        render: impl FnOnce(&dyn Fn(&Site, &Source<'held>) -> Result<Option<String>, DeploymentError>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let read = |at: &Site, source: &Source<'held>| self.supplied(at, source, suppliers);
        DeploymentError::collected::<_, Vec<_>>(input.content.sources().map(|(at, source)| read(at, source)))?;
        render(&read)
    }

    fn known(&self, source: &Source<'held>) -> Result<Option<String>, String> {
        self.supply(source).map(|supply| match supply {
            Supply::Issued(..) | Supply::Authority(..) => None,
            Supply::Text(text) => Some(text.into_owned()),
            Supply::Secret(name) => self.values.secret(name).map(str::to_owned),
        })
    }

    pub(crate) fn specification(&self, key: &SecretString) -> Result<workloads::Program, serde_json::Error> {
        let read = |input: &Input<'held>| (input.content.to_string(), input.content.sources().map(|(_, source)| self.known(source)).collect_vec());
        let (files, variables): (Vec<_>, Vec<_>) = self.inputs.iter().partition_map(|input| match input.destination.try_as_file() {
            Some(place) => Either::Left((input, place)),
            None => Either::Right(input),
        });
        let files = files.into_iter().map(|(input, (path, file))| {
            let identity = sealed(key, &(&file.owner, mode(&input.content, file), file.change, read(input)))?;
            Ok::<_, serde_json::Error>((path.to_owned(), workloads::ProgramFile { source: input.content.to_string(), identity }))
        });
        let sources = variables.iter().filter(|input| !input.destination.is_typed()).map(|input| (input.name(), input.content.to_string()));
        let environment = variables.iter().map(|input| (input.name(), read(input))).collect::<BTreeMap<_, _>>();
        let environment = environment.first_key_value().map(|_| sealed(key, &environment)).transpose()?;
        Ok(workloads::Program { environment, sources: sources.collect(), files: files.collect::<Result<_, _>>()? })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INPUTS]

pub(crate) fn mode(content: &Content<'_>, file: &ProgramFile) -> u32 { file.mode.unwrap_or(if content.is_public() { FileMode::PUBLIC } else { FileMode::PRIVATE }).bits() }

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

pub(crate) fn authority_path(folder: &str, app: &App, key: &Key) -> String { format!("{folder}{}.{key}.pem", app.id.name()) }

pub(crate) fn plain_variables(values: BTreeMap<String, SecretString>) -> BTreeMap<String, String> { values.into_iter().map(|(name, value)| (name, value.expose_secret().to_owned())).collect() }
