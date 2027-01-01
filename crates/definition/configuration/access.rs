use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use strum::VariantArray;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::names::{Key, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::ProcessReference;
use zirbana::resource::connection::{Audience, Capability, Connection, Encoding, Interface};

use crate::descriptions::Calls;
use crate::messages::Messages;
use crate::queries::Query;
use crate::reader::{Files, Reader};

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

// --- [ENTRIES]

pub(crate) struct Entry<'app> {
    pub(crate) key: &'app Key,
    pub(crate) variable: VariableName,
    pub(crate) form: Form,
}

pub(crate) enum Form {
    Setting(Encoding),
    Connection { interface: Interface, message: Option<MessageType>, lease: Option<String> },
}

pub(crate) struct MessageType {
    pub(crate) name: String,
    pub(crate) schema: Value,
}

// --- [APPS]

pub(crate) struct Access<'app> {
    pub(crate) app: &'app Name,
    pub(crate) audience: Audience,
    pub(crate) reader: &'app Reader,
    pub(crate) library: Library,
    pub(crate) entries: Vec<Entry<'app>>,
    pub(crate) fixtures: Option<Fixtures<'app>>,
    pub(crate) messages: Messages,
    pub(crate) queries: Option<BTreeMap<&'app str, Vec<&'app Query<'app>>>>,
    pub(crate) clients: Option<Vec<Client<'app>>>,
}

impl<'app> Access<'app> {
    pub(crate) fn new(document: &Document, app: &'app App, reader: &'app Reader, queries: &'app [Query<'app>], clients: Vec<Client<'app>>) -> Self {
        let audience = app.source.audience();
        let library = match audience {
            Audience::Browser => Library::Embedded,
            Audience::Server => reader.library,
        };
        let is_leased = audience == Audience::Server && (reader.language.layout().copies_fixtures || library == Library::Referenced);
        let messages = Messages::from(app);
        let connections = app.connections().map(|connection| {
            let Connection { key, request, .. } = connection;
            let message = messages.names.get(&connection.address()).zip(request.message()).filter(|_| is_leased);
            let message = message.map(|(name, message)| MessageType { name: name.clone(), schema: json!(message) });
            let lease = request.options().filter(|_| is_leased).map(|_| format!("{:#}", json!(connection.fixture())));
            Entry { key, variable: VariableName::from(key), form: Form::Connection { interface: connection.interface(), message, lease } }
        });
        let encodings = document.settings(app);
        let settings = app.settings.keys().map(|key| Entry { key, variable: VariableName::from(key), form: Form::Setting(encodings.get(key).copied().unwrap_or(Encoding::Secret)) });
        let entries = connections.chain(settings).collect();
        let fixtures = is_leased.then(|| Fixtures {
            local: local_services(document),
            processes: app.processes().filter(|process| !process.run.is_task()).map(|process| (process.name, process.serving_port().map(|_| Interface::Endpoint))).collect(),
        });
        let queries = grouped(queries.iter().filter(|query| query.app == app.id.name().as_ref()).map(|query| (query.resource, [query])));
        let (queries, clients) = (Some(queries).filter(|queries| !queries.is_empty()), Some(clients).filter(|clients| !clients.is_empty()));
        Self { app: app.id.name(), audience, reader, library, entries, fixtures, messages, queries, clients }
    }

    pub(crate) fn interfaces(&self) -> BTreeSet<Interface> {
        let connections = self.entries.iter().filter_map(|entry| if let Form::Connection { interface, .. } = entry.form { Some(interface) } else { None });
        let processes = self.fixtures.iter().flat_map(|fixtures| &fixtures.processes).filter_map(|(_, interface)| *interface);
        connections.chain(self.leases().map(|(_, interface, ..)| interface)).chain(processes).collect()
    }

    pub(crate) fn message_types(&self) -> impl Iterator<Item = (&Entry<'app>, &MessageType)> {
        self.entries.iter().filter_map(|entry| if let Form::Connection { message: Some(message), .. } = &entry.form { Some((entry, message)) } else { None })
    }

    pub(crate) fn leases(&self) -> impl Iterator<Item = (&Entry<'app>, Interface, Option<&MessageType>, &str)> {
        self.entries.iter().filter_map(|entry| {
            let Form::Connection { interface, message, lease: Some(request) } = &entry.form else { return None };
            Some((entry, interface.leased(), message.as_ref(), request.as_str()))
        })
    }

    pub(crate) fn files<const BESIDE: usize>(
        &self,
        reader: String,
        beside: [Option<(PathBuf, String)>; BESIDE],
        queries: fn(&Access<'_>, &BTreeMap<&str, Vec<&Query<'_>>>) -> Files,
        clients: fn(&Access<'_>, &[Client<'_>]) -> Files,
    ) -> Vec<Files> {
        let resources = iter::once((self.reader.path.clone(), reader)).chain(beside.into_iter().flatten()).collect();
        let (queries, clients) = (self.queries.as_ref().map(|declared| queries(self, declared)), self.clients.as_ref().map(|called| clients(self, called)));
        iter::once(Ok(resources)).chain(queries).chain(clients).collect()
    }

    pub(crate) fn beside(&self, name: impl AsRef<Path>, text: String) -> (PathBuf, String) { (self.reader.path.with_file_name(name.as_ref()), text) }
    pub(crate) fn heading(&self, content: &str) -> String { format!("{content} of app `{}`, {SIGNATURE}. Change the app's definition in place of this file.", self.app) }
    pub(crate) fn description(&self) -> String { format!("Resources and settings of app `{}`.", self.app) }
}

pub(crate) struct Fixtures<'app> {
    pub(crate) local: String,
    pub(crate) processes: Vec<(&'app Name, Option<Interface>)>,
}

pub(crate) struct Client<'app> {
    pub(crate) key: &'app Key,
    pub(crate) process: &'app ProcessReference,
    pub(crate) calls: &'app Calls,
    pub(crate) stubs: Vec<(PathBuf, String)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unions() -> impl Iterator<Item = (Capability, Vec<Interface>)> {
    Capability::VARIANTS.iter().map(|&capability| (capability, Interface::VARIANTS.iter().copied().filter(|interface| interface.capabilities().contains(&capability)).collect()))
}

pub(crate) fn request_words() -> impl Iterator<Item = (String, Interface)> { Interface::VARIANTS.iter().filter_map(|interface| Some((interface.request_word()?, interface.leased()))) }

fn local_services(document: &Document) -> String {
    let services = [("selfHosted", json!(document.local.environment.self_hosted)), ("postgres", json!(document.local.environment.postgres))];
    let declared = services.into_iter().filter(|(_, services)| services != &json!([]) && services != &json!({})).map(|(name, services)| (name.to_owned(), services));
    Value::Object(declared.collect::<Map<_, _>>()).to_string()
}
