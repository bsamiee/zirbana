use std::collections::{BTreeMap, BTreeSet};

use genco::Tokens;
use genco::lang::Lang;
use heck::AsUpperCamelCase;
use zirbana::app::{App, Setting};
use zirbana::names::{Key, Name, VariableName};
use zirbana::resource::Request;
use zirbana::resource::connection::{Connection, Encoding, Field, Property};
use zirbana::resource::queue::Role;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RESOURCES_HEADING: &str = "--- [RESOURCES] -----------------------------------------------------------------------";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct PropertyBinding<'app> {
    pub(crate) property: Property,
    pub(crate) variable: &'app VariableName,
    pub(crate) read: Encoding,
    pub(crate) hidden: bool,
}

pub(crate) struct SettingBinding<'app> {
    pub(crate) key: &'app Key,
    pub(crate) variable: VariableName,
    pub(crate) hidden: bool,
}

pub(crate) struct Variables<'app> {
    pub(crate) needs: Vec<(&'app Key, Connection<'app>)>,
    pub(crate) settings: Vec<SettingBinding<'app>>,
    pub(crate) readers: BTreeSet<Encoding>,
}

impl<'app> From<&'app App> for Variables<'app> {
    fn from(app: &'app App) -> Self {
        let needs = app.connections().collect::<Vec<_>>();
        let settings = settings(app).collect::<Vec<_>>();
        let readers = needs.iter().flat_map(|(_, need)| valued(need)).map(|binding| binding.read);
        let readers = readers.chain((!settings.is_empty()).then_some(Encoding::Text)).collect();
        Self { needs, settings, readers }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn valued<'need>(need: &'need Connection<'_>) -> impl Iterator<Item = PropertyBinding<'need>> {
    need.fields.iter().map(|Field { property, variable, encoding, confidential }| {
        let read = match *encoding {
            Encoding::Store => Encoding::Text,
            encoding => encoding,
        };
        PropertyBinding { property: *property, variable, read, hidden: *confidential }
    })
}

fn settings(app: &App) -> impl Iterator<Item = SettingBinding<'_>> {
    app.exposed_settings().map(|(key, setting)| SettingBinding { key, variable: VariableName::from(key), hidden: matches!(setting, Setting::Secret) })
}

pub(crate) fn fixture(app: &App, need: &Connection<'_>) -> Option<serde_json::Value> {
    match (&app.source, need.request) {
        (zirbana::app::source::Source::Files(_), _) | (_, Request::Process(_)) => None,
        (_, Request::Postgres(postgres)) if postgres.structure.is_some() => {
            let request = Request::Postgres(zirbana::resource::postgres::Postgres { structure: app.structure(postgres), ..postgres.clone() });
            Some(serde_json::json!(request))
        }
        (_, request) => Some(serde_json::json!(request)),
    }
}

pub(crate) fn record(need: &Connection<'_>) -> String {
    let category = AsUpperCamelCase(need.kind.to_string());
    let role = need.client_type.map(|client| client.to_string()).or_else(|| need.request.queue_role().filter(|role| *role != Role::Private).map(|role| role.to_string()));
    role.map_or_else(|| category.to_string(), |role| format!("{category}{}", AsUpperCamelCase(role)))
}

pub(crate) fn records<'needs, 'app>(needs: &'needs [(&Key, Connection<'app>)]) -> BTreeMap<String, &'needs Connection<'app>> { needs.iter().map(|(_, need)| (record(need), need)).collect() }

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
