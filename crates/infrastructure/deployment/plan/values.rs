use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::Path;

use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde::{Deserialize, Serialize};
use zirbana::app::App;
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::errors::{Subject, grouped, prefixed};
use zirbana::names::{Key, Name, VariableName};
use zirbana::overrides::Binding;
use zirbana::program::{self, Destination};
use zirbana::reference::{Address, Id, Kind, LOCAL, Producer, RecordedAddress, Segment};
use zirbana::resource::connection::{Connection, Encoding, Property};
use zirbana::values::{Content, Form, Output, SettingValue, Source};
use zirbana_placement::connection::{Bindings, Servers};
use zirbana_placement::services::Hosting;
use zirbana_reachability::paths::Namespace;

use crate::definition::values::{Program, Suppliers, Unstarted, Values};
use crate::errors::waiting;
use crate::grants::Grants;
use crate::host::paths::EngineHome;
use crate::machines::daemons::trust;
use crate::machines::hosts::{Provision, Reached};
use crate::network::connectivity::{Connectivity, Position};
use crate::plan::inventory::Inventory;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INPUTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Inputs {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, Input>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, Input>,
}

impl Extend<Either<(String, Input), (String, Input)>> for Inputs {
    fn extend<I: IntoIterator<Item = Either<(String, Input), (String, Input)>>>(&mut self, inputs: I) {
        for input in inputs {
            let (read, (name, input)) = match input {
                Either::Left(file) => (&mut self.files, file),
                Either::Right(variable) => (&mut self.variables, variable),
            };
            let input = match read.remove(&name) {
                Some(earlier) => Input { state: earlier.state.joined(input.state), ..earlier },
                None => input,
            };
            read.insert(name, input);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Input {
    #[serde(flatten)]
    pub description: Description,
    pub declared: Address,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(flatten)]
    pub state: State,
}

impl fmt::Display for Input {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { description: Description { encoding, sources }, declared, content, state } = self;
        let declared = Some(declared).filter(|declared| declared.kind() == Kind::Environment);
        let sources = (!sources.is_empty()).then(|| sources.iter().format(" and "));
        write!(out, "({encoding}){}{}{state}{}", prefixed(" of ", declared), prefixed(" from ", sources), prefixed(", as ", content.as_ref()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Description {
    #[serde(rename = "type")]
    pub encoding: Encoding,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub sources: BTreeSet<InputSource>,
}

impl From<&program::Input<'_>> for Description {
    fn from(input: &program::Input<'_>) -> Self {
        let sources = input.content.sources().filter_map(|(_, source)| match source {
            Source::Field(field) => Some(InputSource::Output(field.output.clone())),
            Source::Secret(name) => Some(InputSource::Secret(name.clone().into_owned())),
            Source::Literal(_) | Source::Authority(..) => None,
        });
        Self { encoding: input.content.encoding, sources: sources.collect() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum InputSource {
    #[display("{} of {}", _0.field.member(), _0.from)]
    Output(Output),
    #[display("secret {_0}")]
    Secret(VariableName),
}

// --- [STATES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "camelCase")]
#[schemars(rename = "ValueState")]
pub enum State {
    Known {
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<SettingValue>,
    },
    Private,
    Pending {
        needs: BTreeMap<Producer, BTreeSet<String>>,
    },
    Null,
    Failed {
        reason: String,
    },
    Varies,
}

impl State {
    fn read(runs: &NEVec<Box<dyn Suppliers + '_>>, encoding: Encoding, visibility: Visibility, content: impl Fn(&dyn Suppliers) -> Result<Option<SecretSlice<u8>>, DeploymentError>) -> Self {
        runs.nonempty_iter().map(|suppliers| Self::new(encoding, visibility, content(&**suppliers))).reduce(Self::joined)
    }

    fn new(encoding: Encoding, visibility: Visibility, content: Result<Option<SecretSlice<u8>>, DeploymentError>) -> Self {
        match (content, visibility) {
            (Err(DeploymentError::Unsupplied(needs)), _) => Self::Pending { needs },
            (Err(error), _) => Self::Failed { reason: Report::new(&error).to_string() },
            (Ok(None), _) => Self::Null,
            (Ok(Some(_)), Visibility::Private) => Self::Private,
            (Ok(Some(_)), Visibility::Typed) => Self::Known { value: None },
            (Ok(Some(content)), Visibility::Public) => Self::Known { value: str::from_utf8(content.expose_secret()).ok().map(|text| typed(encoding, text)) },
        }
    }

    fn joined(self, other: Self) -> Self {
        match (self, other) {
            (state, other) if state == other => state,
            (failed @ Self::Failed { .. }, _) | (_, failed @ Self::Failed { .. }) => failed,
            (Self::Pending { needs }, Self::Pending { needs: others }) => Self::Pending { needs: grouped(needs.into_iter().chain(others)) },
            (pending @ Self::Pending { .. }, _) | (_, pending @ Self::Pending { .. }) => pending,
            (Self::Known { .. } | Self::Private | Self::Null | Self::Varies, _) => Self::Varies,
        }
    }
}

impl fmt::Display for State {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Known { value: Some(value) } => write!(out, ": {value}"),
            Self::Known { value: None } | Self::Private => out.write_str(", known"),
            Self::Pending { needs } => write!(out, ", {}", waiting(needs)),
            Self::Null => out.write_str(", null, so it is left out"),
            Self::Failed { reason } => write!(out, ", unread: {reason}"),
            Self::Varies => out.write_str(", another one on each machine"),
        }
    }
}

// --- [VISIBILITY]

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Visibility {
    Public,
    Typed,
    Private,
}

impl From<Encoding> for Visibility {
    fn from(encoding: Encoding) -> Self { if encoding.is_public() { Self::Public } else { Self::Private } }
}

impl From<&Content<'_>> for Visibility {
    fn from(content: &Content<'_>) -> Self {
        let sources = content.sources().map(|(_, source)| match source {
            Source::Literal(SettingValue::Text(_)) => Self::Typed,
            Source::Literal(SettingValue::Integer(_) | SettingValue::Boolean(_)) | Source::Authority(..) => Self::Public,
            Source::Secret(_) => Self::Private,
            Source::Field(field) => field.encoding.into(),
        });
        sources.fold(content.encoding.into(), Self::max)
    }
}

// --- [SUPPLIERS]

#[derive(Clone, Copy)]
pub(crate) struct MachineAddresses<'plan> {
    pub environment: &'plan Environment,
    pub grants: &'plan Grants,
    pub inventory: &'plan Inventory,
    pub machines: &'plan BTreeMap<Name, Reached>,
}

impl Suppliers for MachineAddresses<'_> {
    fn machine(&self, id: &Id<{ Kind::Machine }>) -> Result<String, DeploymentError> {
        let is_reconnecting = self.inventory.machines.get(id.name()).and_then(|machine| machine.provision).is_some_and(Provision::is_reconnecting);
        let declared = self.environment.machines.iter().find(|machine| machine.id == *id);
        let host = declared.and_then(|machine| Reached::host(machine, self.machines.get(id.name()).filter(|_| !is_reconnecting)));
        host.map_or_else(|| Unstarted.machine(id), Ok)
    }

    fn granted(&self, contract: &RecordedAddress, property: Property) -> Result<Option<SecretString>, DeploymentError> { self.grants.field(None, contract, property, self.authorities()) }
}

pub(crate) struct Unread;

impl Unread {
    fn answer<T>() -> Result<T, DeploymentError> { Err(DeploymentError::reported(FailureClass::Unavailable, "the state of this environment could not be read")) }
}

impl Suppliers for Unread {
    fn connection(&self, _: &App, _: &Key, _: Property) -> Result<Option<SecretString>, DeploymentError> { Self::answer() }

    fn granted(&self, _: &RecordedAddress, _: Property) -> Result<Option<SecretString>, DeploymentError> { Self::answer() }

    fn machine(&self, _: &Id<{ Kind::Machine }>) -> Result<String, DeploymentError> { Self::answer() }

    fn workload(&self, _: &Address, _: Property) -> Result<Option<String>, DeploymentError> { Self::answer() }
}

struct Planned<'plan> {
    values: Values<'plan>,
    bindings: Bindings<'plan, Hosting>,
    servers: Servers<'plan>,
    consumer: Address,
    machine: &'plan Id<{ Kind::Machine }>,
    addresses: MachineAddresses<'plan>,
}

impl Suppliers for Planned<'_> {
    fn connection(&self, app: &App, key: &Key, property: Property) -> Result<Option<SecretString>, DeploymentError> {
        match self.values.view().binding(app, key) {
            Some((_, Binding::Granted(contract))) => self.granted(contract, property),
            Some((_, Binding::Existing(_) | Binding::Adopt(_) | Binding::Endpoint(_))) | None => Ok(self.bindings.field(self.values.view(), app, (key, property), &self.servers)?),
        }
    }

    fn granted(&self, contract: &RecordedAddress, property: Property) -> Result<Option<SecretString>, DeploymentError> {
        self.addresses.grants.field(Some((&self.consumer, &self.machine.clone().into())), contract, property, &self.servers.authorities)
    }

    fn machine(&self, id: &Id<{ Kind::Machine }>) -> Result<String, DeploymentError> { self.addresses.machine(id) }

    fn workload(&self, workload: &Address, property: Property) -> Result<Option<String>, DeploymentError> { Ok(self.servers.workload(workload, property)?) }

    fn authorities(&self) -> &str { &self.servers.authorities }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn placed<'plan>(connectivity: &'plan Connectivity<'plan>, addresses: MachineAddresses<'plan>) -> BTreeMap<Address, Inputs> {
    let (values, placement) = (connectivity.values(), connectivity.placement);
    inputs(values, |program| {
        let (owner, resources) = (program.owner(), &placement.resources);
        let daemon = placement.daemon(owner);
        let trust = daemon.map(|daemon| trust(EngineHome::new(daemon.scope, Path::new("~")), &connectivity.project));
        let alone = placement.container(owner).map(|container| &container.on).or_else(|| daemon.map(|daemon| &daemon.on));
        let runs = placement.run(owner).into_iter().flat_map(|run| run.on.machines()).chain(alone).map(|machine| {
            let namespace = if trust.is_some() { Namespace::Host } else { Namespace::Container };
            let servers = connectivity.planned(Position { host: machine.into(), namespace }, trust.clone());
            Box::new(Planned { values, bindings: Bindings::new(&resources.instances), servers, consumer: owner.root().clone().into(), machine, addresses }) as Box<dyn Suppliers + 'plan>
        });
        NEVec::try_from_vec(runs.collect()).unwrap_or_else(|| nev![Box::new(Unstarted) as Box<dyn Suppliers + 'plan>])
    })
}

pub(crate) fn inputs<'plan>(values: Values<'plan>, suppliers: impl Fn(&Program<'plan>) -> NEVec<Box<dyn Suppliers + 'plan>>) -> BTreeMap<Address, Inputs> {
    let read = values.programs().flat_map(|program| {
        let (owner, runs) = (program.owner(), suppliers(&program));
        let own = program.inputs().iter().map(|input| {
            let state = State::read(&runs, input.content.encoding, (&input.content).into(), |suppliers| program.content(input, suppliers));
            let reader = match input.destination {
                Destination::Setting(app, _) => Address::from(&app.id),
                Destination::Connection(..) => input.destination.subject().unwrap_or_else(|| owner.clone()),
                Destination::Variable(_) | Destination::File(..) | Destination::Argument(_) | Destination::Mount(..) => owner.clone(),
            };
            let content = match (&input.content.form, &state) {
                (_, State::Known { value: Some(_) }) | (Form::Source(Source::Secret(_) | Source::Field(_) | Source::Authority(..)), _) => None,
                (Form::Source(Source::Literal(_)) | Form::Join(_) | Form::Json(_) | Form::Toml(_) | Form::Base64(_) | Form::Endpoint(_), _) => Some(input.content.to_string()),
            };
            let read = (input.name(), Input { description: Description::from(input), declared: place(&input.content.at.subject), content, state });
            (reader, [if let Destination::File(..) = input.destination { Either::Left(read) } else { Either::Right(read) }])
        });
        own.chain(requested(values, &program, &runs)).collect_vec()
    });
    grouped(read)
}

fn requested(values: Values<'_>, program: &Program<'_>, runs: &NEVec<Box<dyn Suppliers + '_>>) -> Vec<(Address, [Either<(String, Input), (String, Input)>; 1])> {
    let Some(app) = program.owner().root().try_as_app_ref().and_then(|name| values.document.apps.find(name)) else { return Vec::new() };
    let bound = program.inputs().iter().filter_map(|input| if let Destination::Connection(_, key, _) = input.destination { Some(key) } else { None }).collect::<BTreeSet<_>>();
    let unbound = app.connections().filter(|(key, _)| !bound.contains(key));
    let fields = unbound.filter_map(|(key, Connection { fields, .. })| Some((key, app.address(key)?, fields))).flat_map(|(key, address, fields)| {
        let contract = values.view().binding(app, key).and_then(|(_, binding)| if let Binding::Granted(contract) = binding { Some(contract) } else { None });
        fields.into_iter().map(move |field| {
            let output = Output { from: address.clone().into(), field: field.property };
            let state = State::read(runs, field.encoding, field.encoding.into(), |suppliers| {
                let value = contract.map_or_else(|| suppliers.connection(app, key, field.property), |contract| suppliers.granted(contract, field.property))?;
                Ok(value.map(|value| value.expose_secret().as_bytes().to_vec().into()))
            });
            let description = Description { encoding: field.encoding, sources: BTreeSet::from([InputSource::Output(output)]) };
            (address.clone(), [Either::Right((field.variable.to_string(), Input { description, declared: (&app.id).into(), content: None, state }))])
        })
    });
    fields.collect()
}

fn typed(encoding: Encoding, text: &str) -> SettingValue {
    let value = match encoding {
        Encoding::Port | Encoding::Integer => text.parse().ok().map(SettingValue::Integer),
        Encoding::Flag => text.parse().ok().map(SettingValue::Boolean),
        Encoding::Text | Encoding::Secret => None,
    };
    value.unwrap_or_else(|| text.into())
}

fn place(subject: &Subject) -> Address {
    match subject {
        Subject::Declared(address) => address.clone(),
        Subject::Local | Subject::Backend => Segment::Environment(zirbana::literal!(Name, LOCAL)).into(),
    }
}
