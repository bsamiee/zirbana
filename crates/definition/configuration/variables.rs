use std::collections::BTreeSet;

use genco::{Tokens, lang::Lang, quote};
use itertools::Itertools;
use serde_json::{Map, Value, json};
use strum::VariantArray;
use zirbana::app::process::Process;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::{Key, Name, VariableName};
use zirbana::project::Document;
use zirbana::resource::connection::{Capability, Encoding, Interface, Property};
use zirbana::{app::App, app::source::Source};

use crate::discovery::Library;
use crate::messages::Messages;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SIGNATURE: &str = "written by `zirbana generate`";

pub(crate) const LIBRARY: &str = "Written by `cargo xtask generate` from `crates/definition/project/resource/connection.rs`. Change that file in place of this one.";

pub(crate) const WHOLE: &str = "Every resource and setting at once. An error names each variable that is missing or malformed.";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Record {
    pub(crate) interface: Interface,
    pub(crate) public_only: bool,
}

impl Record {
    pub(crate) fn shared() -> impl Iterator<Item = Self> { Interface::VARIANTS.iter().map(|&interface| Self { interface, public_only: false }) }

    pub(crate) const fn capabilities(self) -> &'static [Capability] { if self.public_only { &[] } else { self.interface.capabilities() } }

    pub(crate) fn fields(self) -> impl Iterator<Item = Field> {
        let is_postgres = self.interface.kind().server() == ServiceKind::Resource(ResourceKind::Postgres);
        let fields = self.interface.properties().iter().map(move |&property| Field {
            property,
            encoding: self.interface.encoding(property),
            description: self.interface.describe(property),
            is_database_url: is_postgres && matches!(property, Property::Url | Property::PoolUrl | Property::ReadUrl),
        });
        fields.filter(move |field| !self.public_only || field.encoding.is_public())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Field {
    pub(crate) property: Property,
    pub(crate) encoding: Encoding,
    pub(crate) description: Option<&'static str>,
    pub(crate) is_database_url: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum VariableType {
    Value(Encoding),
    Record(Record),
}

impl VariableType {
    pub(crate) fn name(self, scalar: fn(Encoding) -> &'static str) -> String {
        match self {
            Self::Value(encoding) => scalar(encoding).to_owned(),
            Self::Record(record) => record.interface.to_string(),
        }
    }

    pub(crate) const fn record(self) -> Option<Record> { if let Self::Record(record) = self { Some(record) } else { None } }

    pub(crate) const fn leased(self) -> Self {
        match self {
            Self::Value(_) => self,
            Self::Record(record) => Self::Record(Record { interface: record.interface.leased(), ..record }),
        }
    }
}

pub(crate) struct Entry<'app> {
    pub(crate) key: &'app Key,
    pub(crate) variable: VariableName,
    pub(crate) value_type: VariableType,
    pub(crate) message: Option<MessageType>,
    pub(crate) request: Option<String>,
}

pub(crate) struct MessageType {
    pub(crate) name: String,
    pub(crate) schema: Value,
}

pub(crate) struct Variables<'app> {
    pub(crate) app: &'app Name,
    pub(crate) browser: bool,
    pub(crate) library: Library,
    pub(crate) entries: Vec<Entry<'app>>,
    pub(crate) records: BTreeSet<Record>,
    pub(crate) messages: Messages<'app>,
    pub(crate) processes: Vec<(&'app Name, Option<Record>)>,
    pub(crate) local: String,
}

impl<'app> Variables<'app> {
    pub(crate) fn new(document: &Document, app: &'app App, library: Library) -> Self {
        let (browser, messages) = (matches!(app.source, Source::Files(_)), Messages::from(app));
        let connections = app.connections().map(|(key, connection)| {
            let (interface, address) = (connection.interface, connection.request.address(&app.id, key));
            let declared = messages.names.get(&address).zip(connection.request.message()).filter(|_| !browser);
            Entry {
                key,
                variable: connection.variable,
                value_type: VariableType::Record(Record { interface, public_only: connection.fields.len() != interface.properties().len() }),
                message: declared.map(|(name, message)| MessageType { name: name.clone(), schema: json!(message) }),
                request: connection.request.options().filter(|_| !browser).map(|_| format!("{:#}", json!(app.fixture(connection.request)))),
            }
        });
        let encodings = document.settings(app);
        let settings = app.settings.keys().map(|key| Entry {
            key,
            variable: VariableName::from(key),
            value_type: VariableType::Value(encodings.get(key).copied().unwrap_or(Encoding::Secret)),
            message: None,
            request: None,
        });
        let entries = connections.chain(settings).collect_vec();
        let serving = |process: &Process| app.serving_port(process).map(|_| Record { interface: Interface::Endpoint, public_only: false });
        let processes = app.processes().filter(|(_, process)| !browser && !process.run.is_task()).map(|(name, process)| (name, serving(process))).collect_vec();
        let leased = entries.iter().filter(|entry| entry.request.is_some()).filter_map(|entry| entry.value_type.leased().record());
        let connected = entries.iter().filter_map(|entry| entry.value_type.record());
        let records = connected.chain(leased).chain(processes.iter().filter_map(|(_, record)| *record)).collect();
        Self { app: app.id.name(), browser, library: if browser { Library::Embedded } else { library }, entries, records, messages, processes, local: local_services(document) }
    }

    pub(crate) fn records_without_leases(&self) -> BTreeSet<Record> { self.entries.iter().filter_map(|entry| entry.value_type.record()).collect() }

    pub(crate) fn heading(&self, content: &str) -> String { format!("{content} of app `{}`, {SIGNATURE}. Change the app's definition in place of this file.", self.app) }

    pub(crate) fn description(&self) -> String { format!("Resources and settings of app `{}`.", self.app) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn local_services(document: &Document) -> String {
    let services = [("selfHosted", json!(document.local.self_hosted)), ("postgres", json!(document.local.postgres))];
    let declared = services.into_iter().filter(|(_, services)| services != &json!([]) && services != &json!({})).map(|(name, services)| (name.to_owned(), services));
    Value::Object(declared.collect::<Map<_, _>>()).to_string()
}

pub(crate) fn interfaces(capability: Capability) -> impl Iterator<Item = Interface> { Interface::VARIANTS.iter().copied().filter(move |interface| interface.capabilities().contains(&capability)) }

pub(crate) fn template<'text, L: Lang>(lines: impl IntoIterator<Item = &'text str>) -> Tokens<L> {
    let lines = lines.into_iter().filter(|line| !line.starts_with("// ---"));
    quote!($(for line in lines => $(if line.is_empty() { $['\n'] } else { $line$['\r'] })))
}

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn format_source<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
