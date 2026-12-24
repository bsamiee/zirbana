use std::collections::{BTreeMap, BTreeSet};

use genco::Tokens;
use genco::lang::Lang;
use heck::AsUpperCamelCase;
use zirbana::app::{App, Setting};
use zirbana::names::{Key, Name, VariableName};
use zirbana::resource::Request;
use zirbana::resource::connection::{Connection, Encoding, properties};
use zirbana::resource::queue::Role;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RESOURCES_HEADING: &str = "--- [RESOURCES] -----------------------------------------------------------------------";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct SettingBinding<'app> {
    pub(crate) key: &'app Key,
    pub(crate) variable: VariableName,
    pub(crate) hidden: bool,
}

pub(crate) struct Variables<'app> {
    pub(crate) resources: Vec<(&'app Key, Connection<'app>)>,
    pub(crate) settings: Vec<SettingBinding<'app>>,
    pub(crate) readers: BTreeSet<Encoding>,
}

impl<'app> From<&'app App> for Variables<'app> {
    fn from(app: &'app App) -> Self {
        let resources = app.connections().collect::<Vec<_>>();
        let settings = app.exposed_settings().map(|(key, setting)| SettingBinding { key, variable: VariableName::from(key), hidden: matches!(setting, Setting::Secret) }).collect::<Vec<_>>();
        let encodings = resources.iter().flat_map(|(_, need)| &need.fields).map(|field| if field.encoding == Encoding::Store { Encoding::Text } else { field.encoding });
        let readers = encodings.chain(settings.first().map(|_| Encoding::Text)).collect();
        Self { resources, settings, readers }
    }
}

pub(crate) enum Typed {
    Text,
    Secret,
    Connection(String),
    Public(String),
}

pub(crate) struct Entry<'app> {
    pub(crate) key: &'app Key,
    pub(crate) variable: VariableName,
    pub(crate) typed: Typed,
}

impl<'app> Variables<'app> {
    pub(crate) fn entries(&self) -> Vec<Entry<'app>> {
        let connections =
            self.resources.iter().map(|(key, need)| Entry { key, variable: need.variable.clone(), typed: if is_public(need) { Typed::Public(record(need)) } else { Typed::Connection(record(need)) } });
        let settings = self.settings.iter().map(|setting| Entry { key: setting.key, variable: setting.variable.clone(), typed: if setting.hidden { Typed::Secret } else { Typed::Text } });
        connections.chain(settings).collect()
    }

    pub(crate) fn public_records(&self) -> impl Iterator<Item = (String, &Connection<'app>)> { records(&self.resources).into_iter().filter(|(_, need)| is_public(need)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_public(need: &Connection<'_>) -> bool { properties(need.kind).iter().any(|property| need.fields.iter().all(|field| field.property != *property)) }

pub(crate) fn fixture(app: &App, need: &Connection<'_>) -> Option<serde_json::Value> {
    match (&app.source, need.request) {
        (zirbana::app::source::Source::Files(_), _) => None,
        (_, Request::Postgres(postgres)) => {
            let request = Request::Postgres(zirbana::resource::postgres::Postgres { structure: app.structure(postgres), ..postgres.clone() });
            Some(serde_json::json!(request))
        }
        _ => None,
    }
}

pub(crate) fn record(need: &Connection<'_>) -> String {
    let category = AsUpperCamelCase(need.kind.to_string());
    let role = need.client_type.map(|client| client.to_string()).or_else(|| need.request.queue_role().filter(|role| *role != Role::Private).map(|role| role.to_string()));
    role.map_or_else(|| category.to_string(), |role| format!("{category}{}", AsUpperCamelCase(role)))
}

pub(crate) fn records<'resources, 'app>(resources: &'resources [(&Key, Connection<'app>)]) -> BTreeMap<String, &'resources Connection<'app>> {
    resources.iter().map(|(_, need)| (record(need), need)).collect()
}

pub(crate) fn unread(app: &Name, faults: &str) -> String { format!("app {app} cannot read its resources: {faults}: start it with `zirbana exec {app} -- <command>`") }

pub(crate) fn unset(variable: &str) -> String { format!("{variable} is not set") }

pub(crate) fn malformed(variable: &str, value: &str, form: &str) -> String { format!("{variable} holds {value}, not {form}") }

pub(crate) const fn form(read: Encoding) -> Option<&'static str> {
    match read {
        Encoding::Port => Some("a port from 1 to 65535"),
        Encoding::Flag => Some("true or false"),
        Encoding::Text | Encoding::Store => None,
    }
}

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
