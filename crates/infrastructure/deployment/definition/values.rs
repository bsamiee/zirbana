use core::net::IpAddr;
use core::{convert, ops::Deref};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use zirbana::app::App;
use zirbana::app::source;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::errors::{Refusal, Site};
use zirbana::file::{FileMode, FileOwner, ProgramFile};
use zirbana::names::{Hostname, Name, VariableName};
use zirbana::overrides::EndpointAuthority;
use zirbana::program::{Destination, Input};
use zirbana::reference::{Address, Id, Kind, LOCAL, RecordedAddress, Segment};
use zirbana::resource::connection::{Connection, Property};
use zirbana::values::{Content, Field, Source, Supplier};
use zirbana::{View, literal};
use zirbana_docker::SharedNetwork;
use zirbana_placement::IssuedValue;
use zirbana_placement::connection::CONTAINER_AUTHORITIES;
use zirbana_reachability::paths;
use zirbana_service_manager::supervision::OnChange;

use crate::DeploymentError;
use crate::accounts::credentials::Secret;
use crate::errors::Unsupplied;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Suppliers {
    fn value(&self, issuer: &Issuer<'_>, property: Property) -> Result<Option<SecretString>, DeploymentError> { Err(issuer.unsupplied(property)) }
    fn connections(&self, _: &App) -> Result<Vec<(VariableName, SecretString)>, DeploymentError> { Ok(Vec::new()) }
    fn authorities(&self) -> &str { CONTAINER_AUTHORITIES }
    fn certificates(&self) -> BTreeMap<String, String> { BTreeMap::new() }
    fn shared_inputs(&self) -> Inputs { Inputs::default() }
}

pub(crate) enum Issuer<'value> {
    Connection(Connection<'value>),
    Granted(&'value RecordedAddress),
    Machine(Id<{ Kind::Machine }>),
    Workload(&'value Address),
}

impl Issuer<'_> {
    pub(crate) fn unsupplied(&self, property: Property) -> DeploymentError {
        let address = match self {
            Self::Machine(machine) => return DeploymentError::unsupplied(Address::from(machine).into(), IssuedValue::Address),
            Self::Connection(connection) => connection.address().into(),
            Self::Granted(contract) => RecordedAddress::clone(contract).into(),
            Self::Workload(workload) => Address::clone(workload).into(),
        };
        DeploymentError::unsupplied(address, property.member())
    }
}

pub(crate) struct Unstarted;

impl Suppliers for Unstarted {}

#[derive(Clone, Copy)]
pub(crate) struct Values<'held> {
    pub view: &'held View<'held>,
    pub secrets: &'held BTreeMap<String, SecretString>,
}

impl<'held> Values<'held> {
    pub(crate) fn is_bound<S, O>(self, daemon: &Daemon<S, O>) -> bool { !daemon.after.is_empty() || self.daemon(daemon).is_deferred() }
    pub(crate) fn process(self, app: &App, name: &Name) -> Program<'held> { self.reading(Address::from(&app.id).child(Segment::Process(name.clone())), |_| true) }
    pub(crate) fn environment(self, app: &App, name: &Name) -> Program<'held> { self.reading(Address::from(&app.id).child(Segment::Process(name.clone())), |destination| !destination.is_typed()) }
    pub(crate) fn reader(self, app: &App) -> Program<'held> { self.reading(Address::from(&app.id), Destination::is_typed) }
    pub(crate) fn container<O, I>(self, container: &Container<O, I>) -> Program<'held> { self.reading(Address::from(&container.id), |_| true) }
    pub(crate) fn daemon<S, O>(self, daemon: &Daemon<S, O>) -> Program<'held> { self.reading(Address::from(&daemon.id), |_| true) }
    pub(crate) fn programs(self) -> impl Iterator<Item = Program<'held>> { self.view.running().map(move |program| Program { owner: program.address, inputs: program.inputs, values: self }) }

    pub(crate) fn command(self, app: &App, process: Option<&Name>) -> Program<'held> {
        self.reading(Address::from(&app.id).join(process.cloned().map(Segment::Process)), |destination| !matches!(destination, Destination::File(..)))
    }

    pub(crate) fn build(self, app: &App) -> [Program<'held>; 2] {
        let artifacts = Address::from(&app.id).child(Segment::Artifacts);
        [self.reading(artifacts.clone(), |destination| matches!(destination, Destination::Argument(_))), self.reading(artifacts, |destination| matches!(destination, Destination::Mount(..)))]
    }

    pub(crate) fn endpoint(self, connection: Connection<'_>, suppliers: &dyn Suppliers) -> Result<(BTreeMap<Property, SecretString>, BTreeMap<String, String>), DeploymentError> {
        let connections = self.reading(Address::from(&connection.app.id), |destination| matches!(destination, Destination::Connection(read, _) if read.key == connection.key));
        let program = Program { owner: connection.address(), ..connections };
        let fields = program.inputs.iter().filter_map(|input| {
            let Destination::Connection(_, property) = input.destination else { return None };
            Some(program.read(input, suppliers, |read| Ok(variable(&input.content, &read)?.map(|text| (property, SecretString::from(text))))))
        });
        Ok((DeploymentError::collected(fields.flatten_ok())?, program.certificates(suppliers)?))
    }

    pub(crate) fn named(self) -> impl Iterator<Item = (Address, paths::Endpoint)> {
        let processes = self.document.apps.iter().flat_map(App::processes);
        let processes = processes.filter_map(|process| Some((process.address(), process.reference().hostname().to_string(), process.serving_port()?)));
        let containers = self.environment.containers.iter().filter_map(|container| Some((Address::from(&container.id), container.id.name().to_string(), container.port?)));
        processes.chain(containers).map(|(workload, hostname, port)| (workload, paths::Endpoint { host: Some(url::Host::Domain(hostname)), port: Some(port), .. }))
    }

    fn reading(self, address: Address, reads: impl Fn(Destination<'held>) -> bool) -> Program<'held> {
        let inputs = self.view.program(&address).map_or_default(|program| program.inputs);
        Program { owner: address, inputs: inputs.into_iter().filter(|input| reads(input.destination)).collect(), values: self }
    }

    fn secret(self, name: &VariableName) -> Option<&'held str> { self.secrets.get(name.as_ref()).map(ExposeSecret::expose_secret) }
}

impl<'held> Deref for Values<'held> {
    type Target = View<'held>;

    fn deref(&self) -> &View<'held> { self.view }
}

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
    pub(crate) fn authorities(&self) -> impl Iterator<Item = &EndpointAuthority<'held>> { self.inputs.iter().flat_map(|input| input.content.authorities()) }
    pub(crate) fn pending(&self) -> impl Iterator<Item = Destination<'held>> { self.inputs.iter().filter(|input| self.is_pending(input)).map(|input| input.destination) }
    pub(crate) fn is_deferred(&self) -> bool { self.pending().next().is_some() }

    pub(crate) fn connections(&self) -> impl Iterator<Item = Connection<'held>> {
        self.fields().filter_map(|field| if let Supplier::Connection(connection) = field.supplier { Some(connection) } else { None })
    }

    pub(crate) fn requirements(&self) -> impl Iterator<Item = (Secret, Address)> {
        self.inputs.iter().flat_map(|input| {
            let subject = input.destination.subject().unwrap_or_else(|| self.owner.clone());
            input.content.secrets().map(move |name| (Secret::Named(name.clone()), subject.clone()))
        })
    }

    pub(crate) fn without<Value>(mut self, supplied: &BTreeMap<String, Value>) -> Self {
        self.inputs.retain(|input| !supplied.contains_key(&input.name()));
        self
    }

    pub(crate) fn settled(self) -> Self {
        let inputs = self.inputs.iter().filter(|input| !self.is_pending(input)).cloned().collect();
        Self { inputs, ..self }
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
            Some(certificate.map(|certificate| (authority_path(suppliers.authorities(), authority.connection), certificate)))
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

    fn is_pending(&self, input: &Input<'held>) -> bool {
        input.content.authorities().next().is_some() || input.content.sources().any(|(_, source)| matches!(self.supply(source), Ok(Supply::Issued(..) | Supply::Authority(..))))
    }

    fn supply<'value>(&'value self, source: &'value Source<'held>) -> Result<Supply<'value>, String> {
        let (owner, view) = (&self.owner, self.values.view);
        let environment = view.environment;
        let field = match source {
            Source::Authority(Connection { app, key, .. }) if owner.kind() == Kind::Artifacts =>
                return Err(format!("needs the certificate authority of `{key}` of `{}` in a file, which no image build has. Mount a `secret` that holds what the build needs", app.id)),
            Source::Authority(connection) => return Ok(Supply::Authority(*connection)),
            Source::Secret(name) => return Ok(Supply::Secret(name)),
            Source::Literal(literal) => return Ok(Supply::Text(literal.to_string().into())),
            Source::Field(field) => field,
        };
        let issued = |issuer| Supply::Issued(issuer, field.output.field);
        view.available(field.supplier)?;
        match (field.supplier, field.output.field) {
            (Supplier::Connection(connection), property) if owner.kind() == Kind::Artifacts => {
                let supplier = connection.address();
                Err(format!("needs `{}` of `{supplier}`, which its server issues after images are built. Mount a `secret` that holds what the build needs", property.member()))
            }
            (Supplier::Connection(connection), _) => Ok(issued(Issuer::Connection(connection))),
            (Supplier::Process { address, .. } | Supplier::Container(address), Property::PublicUrl) if !environment.is_local() => view.public_url(address).map(|url| Supply::Text(url.into())),
            (Supplier::Process { address, .. } | Supplier::Container(address), _) if environment.is_local() || owner.kind() != Kind::Daemon => Ok(issued(Issuer::Workload(address))),
            (Supplier::Container(address), _) => Err(format!("needs `{address}`, whose port is open to containers alone")),
            (Supplier::Process { address, process }, _) => {
                let is_published = process.port.is_some() && !environment.preview && !view.routes().any(|route| route.route.target.declared() == Some(address));
                is_published.then_some(issued(Issuer::Workload(address))).ok_or_else(|| format!("needs `{address}` on a fixed host port, which it does not publish"))
            }
            (Supplier::Route { hostname, .. }, property) => {
                let hostname = environment.preview_routes.get(hostname).unwrap_or(hostname);
                let route = view.routes().filter(|route| route.hostname == *hostname).min_by_key(|route| route.route.visibility());
                let supplied = route.map(|route| if property == Property::Host { Ok(route.hostname.to_string()) } else { view.url(route) });
                supplied.transpose()?.map(|text| Supply::Text(text.into())).ok_or_else(|| format!("needs {}, which this environment does not answer", field.output))
            }
            (Supplier::Computer, _) if owner.kind() == Kind::Artifacts => Err("needs a server on this computer, which an image build does not reach".to_owned()),
            (Supplier::Computer, _) => Ok(issued(Issuer::Machine(literal!(Id<Machine>, LOCAL)))),
            (Supplier::Machine { name, .. }, _) => Ok(issued(Issuer::Machine(name.clone().into()))),
            (Supplier::Granted(contract), property) if owner.kind() == Kind::Artifacts && !field.encoding.is_public() =>
                Err(format!("needs `{}` of `{contract}`, which its backend issues after images are built. Mount a `secret` that holds what the build needs", property.member())),
            (Supplier::Granted(contract), _) => Ok(issued(Issuer::Granted(contract))),
        }
    }

    fn supplied(&self, at: &Site, source: &Source<'held>, suppliers: &dyn Suppliers) -> Result<Option<String>, DeploymentError> {
        let supply = self.supply(source).map_err(|reason| at.clone().refuse(reason))?;
        let supplied = match supply {
            Supply::Issued(issuer, property) => suppliers.value(&issuer, property).map(|value| value.map(|value| value.expose_secret().to_owned())),
            Supply::Authority(connection) => Ok(Some(authority_path(suppliers.authorities(), connection))),
            Supply::Secret(name) => self.values.secret(name).map(|secret| Some(secret.to_owned())).ok_or_else(|| Secret::Named(name.clone()).unset(self.owner.clone()).into()),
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

    pub(crate) fn known(&self, source: &Source<'held>) -> Result<Option<String>, String> {
        self.supply(source).map(|supply| match supply {
            Supply::Issued(..) | Supply::Authority(..) => None,
            Supply::Text(text) => Some(text.into_owned()),
            Supply::Secret(name) => self.values.secret(name).map(str::to_owned),
        })
    }
}

enum Supply<'value> {
    Issued(Issuer<'value>, Property),
    Authority(Connection<'value>),
    Secret(&'value VariableName),
    Text(Cow<'value, str>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn mode(content: &Content<'_>, file: &ProgramFile) -> u32 { file.mode.unwrap_or(if content.is_public() { FileMode::PUBLIC } else { FileMode::PRIVATE }).bits() }
pub(crate) fn authority_path(folder: &str, Connection { app, key, .. }: Connection<'_>) -> String { format!("{folder}{}.{key}.pem", app.id.name()) }
pub(crate) fn plain_variables(values: BTreeMap<String, SecretString>) -> BTreeMap<String, String> { values.into_iter().map(|(name, value)| (name, value.expose_secret().to_owned())).collect() }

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
