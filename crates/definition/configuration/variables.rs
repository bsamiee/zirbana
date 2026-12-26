use std::collections::BTreeSet;

use genco::{Tokens, lang::Lang, quote};
use serde_json::json;
use strum::VariantArray;
use zirbana::names::{Key, Name, VariableName};
use zirbana::resource::connection::{Encoding, Interface, Property};
use zirbana::resource::message::Message;
use zirbana::{app::App, app::source::Source};
use zirbana::{reference::Address, resource::Request};

use crate::discovery::Library;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SIGNATURE: &str = "written by `zirbana generate`";

pub(crate) const LIBRARY: &str = "Written by `cargo xtask generate` from `crates/definition/project/resource/connection.rs`. Change that file in place of this one.";

pub(crate) const WHOLE: &str = "Every resource and setting at once. An error names each variable that is missing or malformed.";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Record {
    pub(crate) interface: Interface,
    pub(crate) is_public: bool,
}

impl Record {
    pub(crate) fn shared() -> impl Iterator<Item = Self> { Interface::VARIANTS.iter().map(|&interface| Self { interface, is_public: false }) }

    pub(crate) fn fields(self) -> impl Iterator<Item = Field> {
        let fields = self.interface.properties().iter().map(move |&property| Field { property, encoding: self.interface.encoding(property), description: self.interface.describe(property) });
        fields.filter(move |field| !(self.is_public && field.encoding == Encoding::Secret))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Field {
    pub(crate) property: Property,
    pub(crate) encoding: Encoding,
    pub(crate) description: Option<&'static str>,
}

#[derive(Clone, Copy)]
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
}

pub(crate) struct Entry<'app> {
    pub(crate) key: &'app Key,
    pub(crate) variable: VariableName,
    pub(crate) value_type: VariableType,
    pub(crate) message: Option<(Address, &'app Message)>,
    pub(crate) fixture: Option<String>,
}

pub(crate) struct Variables<'app> {
    pub(crate) app: &'app Name,
    pub(crate) browser: bool,
    pub(crate) entries: Vec<Entry<'app>>,
    pub(crate) records: BTreeSet<Record>,
}

impl<'app> From<&'app App> for Variables<'app> {
    fn from(app: &'app App) -> Self {
        let browser = matches!(app.source, Source::Files(_));
        let connection_record = |interface| Record { interface, is_public: browser };
        let connections = app.connections().map(|(key, connection)| {
            let fixture = match (connection.request, browser) {
                (Request::Postgres(postgres), false) => Some(format!("{:#}", json!(Request::Postgres(app.fixture(postgres))))),
                _ => None,
            };
            let message = (!browser).then_some(key).and_then(|key| app.address(key)).zip(connection.request.message());
            Entry { key, variable: connection.variable, value_type: VariableType::Record(connection_record(connection.interface)), message, fixture }
        });
        let settings =
            app.settings.iter().map(|(key, setting)| Entry { key, variable: VariableName::from(key), value_type: VariableType::Value(Encoding::from(setting)), message: None, fixture: None });
        let entries = connections.chain(settings).collect::<Vec<_>>();
        let records = entries.iter().filter_map(|entry| match entry.value_type {
            VariableType::Record(record) => Some(record),
            VariableType::Value(_) => None,
        });
        let records = records.collect();
        Self { app: app.id.name(), browser, entries, records }
    }
}

impl Variables<'_> {
    pub(crate) fn heading(&self) -> String { format!("Resources of app `{}`, {SIGNATURE}. Change the app's definition in place of this file.", self.app) }

    pub(crate) fn description(&self) -> String { format!("Resources and settings of app `{}`.", self.app) }

    pub(crate) fn referenced_and_embedded(&self, library: Library) -> (Vec<Record>, Vec<Record>) {
        self.records.iter().copied().partition(|record| library == Library::Referenced && record.fields().count() == record.interface.properties().len())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn template<'text, L: Lang>(lines: impl IntoIterator<Item = &'text str>) -> Tokens<L> {
    let lines = lines.into_iter().filter(|line| !line.starts_with("// ---"));
    quote!($(for line in lines => $(if line.is_empty() { $['\n'] } else { $line$['\r'] })))
}

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn format_source<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
