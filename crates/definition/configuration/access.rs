use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::{Map, Value, json};
use strum::VariantArray;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::{Key, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::ProcessReference;
use zirbana::resource::connection::{Capability, Encoding, Interface, Property};

use crate::descriptions::Calls;
use crate::messages::Messages;
use crate::queries::Query;
use crate::reader::Inputs;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SIGNATURE: &str = "written by `zirbana generate`";

pub(crate) const LIBRARY: &str = "Written by `cargo xtask generate` from `crates/definition/project/resource/connection.rs`. Change that file in place of this one.";

pub(crate) const WHOLE: &str = "Every resource and setting at once. An error names each variable that is missing or malformed.";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Library {
    Embedded,
    Referenced,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Audience {
    Server,
    Browser,
}

impl Audience {
    pub(crate) const fn capabilities(self, interface: Interface) -> &'static [Capability] {
        match self {
            Self::Server => interface.capabilities(),
            Self::Browser => &[],
        }
    }

    pub(crate) fn fields(self, interface: Interface) -> impl Iterator<Item = Field> {
        let is_postgres = interface.kind().server() == ServiceKind::Resource(ResourceKind::Postgres);
        let fields = interface.properties().iter().map(move |&property| Field {
            property,
            encoding: interface.encoding(property),
            description: interface.describe(property),
            is_database_url: is_postgres && matches!(property, Property::Url | Property::PoolUrl | Property::ReadUrl),
        });
        fields.filter(move |field| self == Self::Server || field.encoding.is_public())
    }
}

pub(crate) struct Field {
    pub(crate) property: Property,
    pub(crate) encoding: Encoding,
    pub(crate) description: Option<&'static str>,
    pub(crate) is_database_url: bool,
}

// --- [ENTRIES]

pub(crate) struct Entry<'app> {
    pub(crate) key: &'app Key,
    pub(crate) variable: VariableName,
    pub(crate) form: Form,
}

impl Entry<'_> {
    pub(crate) const fn connection(&self) -> Option<&Connection> {
        match &self.form {
            Form::Setting(_) => None,
            Form::Connection(connection) => Some(connection),
        }
    }
}

pub(crate) enum Form {
    Setting(Encoding),
    Connection(Connection),
}

pub(crate) struct Connection {
    pub(crate) interface: Interface,
    pub(crate) message: Option<MessageType>,
    pub(crate) lease: Option<Lease>,
}

pub(crate) struct MessageType {
    pub(crate) name: String,
    pub(crate) schema: Value,
}

pub(crate) struct Lease {
    pub(crate) interface: Interface,
    pub(crate) request: String,
}

pub(crate) struct Fixtures<'app> {
    pub(crate) local: String,
    pub(crate) processes: Vec<(&'app Name, Option<Interface>)>,
}

// --- [APPS]

pub(crate) struct Client<'app> {
    pub(crate) key: &'app Key,
    pub(crate) process: &'app ProcessReference,
    pub(crate) calls: &'app Calls,
    pub(crate) stubs: &'app [(PathBuf, String)],
}

pub(crate) struct Access<'app> {
    pub(crate) app: &'app Name,
    pub(crate) audience: Audience,
    pub(crate) library: Library,
    pub(crate) entries: Vec<Entry<'app>>,
    pub(crate) fixtures: Option<Fixtures<'app>>,
    pub(crate) messages: Messages,
    pub(crate) queries: &'app [Query<'app>],
    pub(crate) clients: Vec<Client<'app>>,
    pub(crate) features: &'app BTreeSet<String>,
}

impl<'app> Access<'app> {
    pub(crate) fn new(document: &Document, app: &'app App, Inputs { queries, interfaces, stubs }: Inputs<'app>, library: Library, copies_fixtures: bool, features: &'app BTreeSet<String>) -> Self {
        let (audience, library) = match app.source {
            Source::Files(_) => (Audience::Browser, Library::Embedded),
            Source::Base(_) | Source::Image(_) | Source::Dockerfile(_) => (Audience::Server, library),
        };
        let is_leased = audience == Audience::Server && (copies_fixtures || library == Library::Referenced);
        let messages = Messages::from(app);
        let connections = app.connections().map(|(key, connection)| {
            let (interface, request) = (connection.interface, connection.request);
            let message = messages.names.get(&request.address(&app.id, key)).zip(request.message()).filter(|_| is_leased);
            let lease = request.options().filter(|_| is_leased);
            let form = Form::Connection(Connection {
                interface,
                message: message.map(|(name, message)| MessageType { name: name.clone(), schema: json!(message) }),
                lease: lease.map(|_| Lease { interface: interface.leased(), request: format!("{:#}", json!(app.fixture(request))) }),
            });
            Entry { key, variable: connection.variable, form }
        });
        let encodings = document.settings(app);
        let settings = app.settings.keys().map(|key| Entry { key, variable: VariableName::from(key), form: Form::Setting(encodings.get(key).copied().unwrap_or(Encoding::Secret)) });
        let entries = connections.chain(settings).collect();
        let fixtures = is_leased.then(|| Fixtures {
            local: local_services(document),
            processes: app.processes().filter(|(_, process)| !process.run.is_task()).map(|(name, process)| (name, app.serving_port(process).map(|_| Interface::Endpoint))).collect(),
        });
        let clients = app.resources.iter().filter_map(|(key, request)| {
            let process = request.try_as_process_ref()?;
            let (_, interface) = interfaces.iter().find(|(described, _)| described == process)?;
            let stubs = stubs.iter().find(|(described, _)| described == process).map_or(&[][..], |(_, files)| files.as_slice());
            Some(Client { key, process, calls: &interface.calls, stubs })
        });
        Self { app: app.id.name(), audience, library, entries, fixtures, messages, queries, clients: clients.collect(), features }
    }

    pub(crate) fn interfaces(&self) -> BTreeSet<Interface> {
        let connections = self.entries.iter().filter_map(Entry::connection).flat_map(|connection| [Some(connection.interface), connection.lease.as_ref().map(|lease| lease.interface)]);
        let processes = self.fixtures.iter().flat_map(|fixtures| &fixtures.processes).map(|(_, interface)| *interface);
        connections.chain(processes).flatten().collect()
    }

    pub(crate) fn leases(&self) -> impl Iterator<Item = (&Entry<'app>, &Connection, &Lease)> {
        self.entries.iter().filter_map(|entry| {
            let connection = entry.connection()?;
            Some((entry, connection, connection.lease.as_ref()?))
        })
    }

    pub(crate) fn heading(&self, content: &str) -> String { format!("{content} of app `{}`, {SIGNATURE}. Change the app's definition in place of this file.", self.app) }

    pub(crate) fn description(&self) -> String { format!("Resources and settings of app `{}`.", self.app) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn local_services(document: &Document) -> String {
    let services = [("selfHosted", json!(document.local.self_hosted)), ("postgres", json!(document.local.postgres))];
    let declared = services.into_iter().filter(|(_, services)| services != &json!([]) && services != &json!({})).map(|(name, services)| (name.to_owned(), services));
    Value::Object(declared.collect::<Map<_, _>>()).to_string()
}

pub(crate) fn unions() -> impl Iterator<Item = (Capability, Vec<Interface>)> {
    Capability::VARIANTS.iter().map(|&capability| (capability, Interface::VARIANTS.iter().copied().filter(|interface| interface.capabilities().contains(&capability)).collect()))
}

pub(crate) fn request_words() -> impl Iterator<Item = (String, Interface)> { Interface::VARIANTS.iter().filter_map(|interface| Some((interface.request_word()?, interface.leased()))) }
