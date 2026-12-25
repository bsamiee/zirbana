use std::collections::BTreeMap;

use genco::Tokens;
use genco::lang::Lang;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::names::{Key, Name, VariableName};
use zirbana::resource::Request;
use zirbana::resource::connection::{Connection, Encoding};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RESOURCES_HEADING: &str = "--- [RESOURCES] -----------------------------------------------------------------------";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) enum Typed {
    Plain(Encoding),
    Connection { record: String, public: bool },
}

pub(crate) struct Entry<'app> {
    pub(crate) key: &'app Key,
    pub(crate) variable: VariableName,
    pub(crate) typed: Typed,
    pub(crate) fixture: Option<Request>,
}

pub(crate) struct Variables<'app> {
    pub(crate) app: &'app Name,
    pub(crate) browser: bool,
    pub(crate) entries: Vec<Entry<'app>>,
    pub(crate) records: BTreeMap<String, Connection<'app>>,
}

impl<'app> From<&'app App> for Variables<'app> {
    fn from(app: &'app App) -> Self {
        let browser = matches!(app.source, Source::Files(_));
        let connections = app.connections().map(|(key, need)| {
            let fixture = match need.request {
                Request::Postgres(postgres) if !browser => Some(Request::Postgres(app.fixture(postgres))),
                _ => None,
            };
            Entry { key, variable: need.variable.clone(), typed: Typed::Connection { record: need.interface.to_string(), public: is_public(&need) }, fixture }
        });
        let settings = app.exposed_settings().map(|(key, setting)| Entry { key, variable: VariableName::from(key), typed: Typed::Plain(Encoding::from(setting)), fixture: None });
        Self { app: app.id.name(), browser, entries: connections.chain(settings).collect(), records: app.connections().map(|(_, need)| (need.interface.to_string(), need)).collect() }
    }
}

impl Variables<'_> {
    pub(crate) fn public_records(&self) -> impl Iterator<Item = (&String, &Connection<'_>)> { self.records.iter().filter(|(_, need)| is_public(need)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn is_public(need: &Connection<'_>) -> bool { need.fields.len() < need.interface.properties().len() }

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
