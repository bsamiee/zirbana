use std::collections::BTreeSet;

use genco::Tokens;
use genco::lang::Lang;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::names::{Key, Name, VariableName};
use zirbana::resource::Request;
use zirbana::resource::connection::{Encoding, Interface, Property};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SIGNATURE: &str = "written by `zirbana generate`";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Record {
    pub(crate) interface: Interface,
    pub(crate) is_public: bool,
}

impl Record {
    pub(crate) fn fields(self) -> impl Iterator<Item = Field> {
        let fields = self.interface.properties().iter().map(move |&property| Field { property, encoding: self.interface.encoding(property), doc: self.interface.describe(property) });
        fields.filter(move |field| !(self.is_public && field.encoding == Encoding::Secret))
    }

    pub(crate) fn is_shared(self) -> bool { self.fields().count() == self.interface.properties().len() }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Field {
    pub(crate) property: Property,
    pub(crate) encoding: Encoding,
    pub(crate) doc: Option<&'static str>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Typed {
    Value(Encoding),
    Record(Record),
}

#[derive(Debug)]
pub(crate) struct Entry<'app> {
    pub(crate) key: &'app Key,
    pub(crate) variable: VariableName,
    pub(crate) typed: Typed,
    pub(crate) fixture: Option<Request>,
}

#[derive(Debug)]
pub(crate) struct Variables<'app> {
    pub(crate) app: &'app Name,
    pub(crate) browser: bool,
    pub(crate) entries: Vec<Entry<'app>>,
    pub(crate) records: BTreeSet<Record>,
}

impl<'app> From<&'app App> for Variables<'app> {
    fn from(app: &'app App) -> Self {
        let browser = matches!(app.source, Source::Files(_));
        let record = |interface| Record { interface, is_public: browser };
        let connections = app.connections().map(|(key, connection)| {
            let fixture = match connection.request {
                Request::Postgres(postgres) if !browser => Some(Request::Postgres(app.fixture(postgres))),
                _ => None,
            };
            Entry { key, variable: connection.variable, typed: Typed::Record(record(connection.interface)), fixture }
        });
        let settings = app.exposed_settings().map(|(key, setting)| Entry { key, variable: VariableName::from(key), typed: Typed::Value(Encoding::from(setting)), fixture: None });
        Self { app: app.id.name(), browser, entries: connections.chain(settings).collect(), records: app.connections().map(|(_, connection)| record(connection.interface)).collect() }
    }
}

impl Variables<'_> {
    pub(crate) fn heading(&self) -> String { format!("Resources of app `{}`, {SIGNATURE}. Change the app's definition in place of this file.", self.app) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
