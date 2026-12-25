use std::collections::BTreeSet;

use genco::lang::Lang;
use genco::{Tokens, quote};
use serde_json::json;
use strum::VariantArray;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::names::VariableName;
use zirbana::resource::Request;
use zirbana::resource::connection::{Encoding, Interface, Property};
use zirbana::resource::queue::{Queue, Receive, Received};

use crate::location::Library;
use crate::messages::{Definition, Messages, Type};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SIGNATURE: &str = "written by `zirbana generate`";

pub(crate) const LIBRARY: &str = "Written by `cargo xtask generate` from `crates/definition/project/resource/connection.rs`. Change that file in place of this one.";

pub(crate) const WHOLE: &str = "Every resource and setting at once. An error names each variable that is missing or malformed.";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Scalar {
    pub(crate) node: &'static str,
    pub(crate) python: &'static str,
    pub(crate) rust: &'static str,
    pub(crate) csharp: &'static str,
}

impl From<Encoding> for Scalar {
    fn from(encoding: Encoding) -> Self {
        let [node, python, rust, csharp] = match encoding {
            Encoding::Text => ["string", "str", "String", "string"],
            Encoding::Secret => ["string", "Secret", "Secret", "Secret"],
            Encoding::Port => ["number", "Port", "core::num::NonZero<u16>", "int"],
            Encoding::Integer => ["number", "int", "i64", "long"],
            Encoding::Flag => ["boolean", "bool", "bool", "bool"],
        };
        Self { node, python, rust, csharp }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Record {
    pub(crate) interface: Interface,
    pub(crate) properties: Vec<Property>,
}

impl Record {
    pub(crate) fn every() -> impl Iterator<Item = Self> { Interface::VARIANTS.iter().map(|&interface| Self { interface, properties: interface.properties().to_vec() }) }

    pub(crate) fn is_whole(&self) -> bool { self.properties == self.interface.properties() }

    pub(crate) fn fields(&self) -> impl Iterator<Item = (Property, Encoding, Option<&'static str>)> {
        self.properties.iter().map(move |&property| (property, self.interface.encoding(property), self.interface.describe(property)))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Typed {
    Value(Encoding),
    Record(Interface),
}

impl Typed {
    pub(crate) fn name(self, scalar: fn(Scalar) -> &'static str) -> String {
        match self {
            Self::Value(encoding) => scalar(encoding.into()).to_owned(),
            Self::Record(interface) => interface.to_string(),
        }
    }
}

pub(crate) struct Entry<'app> {
    pub(crate) name: String,
    pub(crate) variable: VariableName,
    pub(crate) typed: Typed,
    pub(crate) message: Option<Type<'app>>,
    pub(crate) fixture: Option<String>,
}

pub(crate) struct Variables<'app> {
    pub(crate) app: &'app str,
    pub(crate) browser: bool,
    pub(crate) entries: Vec<Entry<'app>>,
    pub(crate) records: BTreeSet<Record>,
    pub(crate) definitions: Vec<Definition<'app>>,
}

impl<'app> Variables<'app> {
    pub(crate) fn new(app: &'app App, name: impl Fn(&str) -> String) -> Self {
        let browser = matches!(app.source, Source::Files(_));
        let mut messages = Messages::default();
        let connections = app.connections().map(|(key, connection)| {
            let fixture = match connection.request {
                Request::Postgres(postgres) if !browser => Some(format!("{:#}", json!(Request::Postgres(app.fixture(postgres))))),
                _ => None,
            };
            let named = match connection.request {
                Request::Queue(Queue { name: Some(queue), .. }) | Request::Receive(Receive { queue: Received { name: queue, .. }, .. }) => queue.as_ref(),
                _ => key.as_ref(),
            };
            let message = connection.request.message().filter(|_| !browser).map(|message| messages.define(named, message));
            Entry { name: name(key.as_ref()), variable: connection.variable, typed: Typed::Record(connection.interface), message, fixture }
        });
        let settings = app.settings.iter().map(|(key, setting)| Entry { name: name(key.as_ref()), variable: key.into(), typed: Typed::Value(setting.into()), message: None, fixture: None });
        let entries = connections.chain(settings).collect();
        let records = app.connections().map(|(_, connection)| Record { interface: connection.interface, properties: connection.fields.iter().map(|field| field.property).collect() });
        Self { app: app.id.name().as_ref(), browser, entries, records: records.collect(), definitions: messages.definitions }
    }

    pub(crate) fn heading(&self) -> String { format!("Resources of app `{}`, {SIGNATURE}. Change the app's definition in place of this file.", self.app) }

    pub(crate) fn description(&self) -> String { format!("Resources and settings of app `{}`.", self.app) }

    pub(crate) fn fixtures(&self) -> impl Iterator<Item = (&Entry<'app>, &str)> { self.entries.iter().filter_map(|entry| Some((entry, entry.fixture.as_deref()?))) }

    pub(crate) fn shared_and_own(&self, library: Library) -> (Vec<&Record>, Vec<&Record>) {
        self.records.iter().partition(|record| library == Library::Referenced && record.is_whole())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn passage<'text, L: Lang>(lines: impl IntoIterator<Item = &'text str>) -> Tokens<L> {
    let lines = lines.into_iter().filter(|line| !line.starts_with("// ---"));
    quote!($(for line in lines => $(if line.is_empty() { $['\n'] } else { $line$['\r'] })))
}

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
