use std::collections::BTreeMap;

use genco::Tokens;
use genco::lang::Lang;
use heck::AsUpperCamelCase;
use zirbana::app::source::Source;
use zirbana::app::{App, Setting};
use zirbana::names::{Key, Name, VariableName};
use zirbana::resource::connection::{Connection, Encoding, properties};
use zirbana::resource::queue::Role;
use zirbana::resource::{Request, postgres};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RESOURCES_HEADING: &str = "--- [RESOURCES] -----------------------------------------------------------------------";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) enum Typed {
    Plain(Encoding),
    Secret,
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
            Entry { key, variable: need.variable.clone(), typed: Typed::Connection { record: record(&need), public: is_public(&need) }, fixture }
        });
        let settings = app.exposed_settings().map(|(key, setting)| {
            let typed = match setting {
                Setting::Secret {} => Typed::Secret,
                Setting::Plain(postgres::Setting::Text(_)) => Typed::Plain(Encoding::Text),
                Setting::Plain(postgres::Setting::Integer(_)) => Typed::Plain(Encoding::Integer),
                Setting::Plain(postgres::Setting::Boolean(_)) => Typed::Plain(Encoding::Flag),
            };
            Entry { key, variable: VariableName::from(key), typed, fixture: None }
        });
        Self { app: app.id.name(), browser, entries: connections.chain(settings).collect(), records: app.connections().map(|(_, need)| (record(&need), need)).collect() }
    }
}

impl Variables<'_> {
    pub(crate) fn public_records(&self) -> impl Iterator<Item = (&String, &Connection<'_>)> { self.records.iter().filter(|(_, need)| is_public(need)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_public(need: &Connection<'_>) -> bool { properties(need.kind).iter().any(|property| need.fields.iter().all(|field| field.property != *property)) }

fn record(need: &Connection<'_>) -> String {
    let category = AsUpperCamelCase(need.kind.to_string());
    let role = need.client_type.map(|client| client.to_string()).or_else(|| need.request.queue_role().filter(|role| *role != Role::Private).map(|role| role.to_string()));
    role.map_or_else(|| category.to_string(), |role| format!("{category}{}", AsUpperCamelCase(role)))
}

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
