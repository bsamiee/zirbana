use std::collections::{BTreeMap, BTreeSet};

use heck::AsUpperCamelCase;
use zirbana_document::application::connection::{Connection, Encoding, Field};
use zirbana_document::application::{App, Setting};
use zirbana_document::catalog::Property;
use zirbana_document::names::{Key, Name, VariableName};
use zirbana_document::service::{QueueRole, Request};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const RESOURCES_HEADING: &str = "--- [RESOURCES] -----------------------------------------------------------------------";

// --- [MODELS] --------------------------------------------------------------------------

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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) struct Access<'app> {
    pub(crate) needs: Vec<(&'app Key, Connection<'app>)>,
    pub(crate) settings: Vec<SettingBinding<'app>>,
    pub(crate) readers: BTreeSet<Encoding>,
}

impl<'app> From<&'app App> for Access<'app> {
    fn from(app: &'app App) -> Self {
        let needs = app.connections().collect::<Vec<_>>();
        let settings = settings(app).collect::<Vec<_>>();
        let readers = needs.iter().flat_map(|(_, need)| valued(need)).map(|binding| binding.read);
        let readers = readers.chain((!settings.is_empty()).then_some(Encoding::Text)).collect();
        Self { needs, settings, readers }
    }
}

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

#[expect(clippy::expect_used, reason = "A request holds text, numbers, words, and UTF-8 folders alone, each of which JSON writes")]
pub(crate) fn fixture(app: &App, need: &Connection<'_>) -> Option<String> {
    let request = match (&app.source, need.request) {
        (zirbana_document::application::source::Source::Files(_), _) | (_, Request::Process(_)) => return None,
        (_, Request::Postgres(postgres)) if postgres.structure.is_some() => {
            return Some(
                serde_json::to_string(&Request::Postgres(zirbana_document::catalog::postgres::Postgres { structure: app.structure(postgres), ..postgres.clone() }))
                    .expect("a fixture request in its definition-root form"),
            );
        }
        (_, request) => request,
    };
    Some(serde_json::to_string(request).expect("a request in its document form"))
}

pub(crate) fn record(need: &Connection<'_>) -> String {
    let category = AsUpperCamelCase(need.category.to_string());
    let role = need.client_type.map(|client| client.to_string()).or_else(|| need.request.queue_role().filter(|role| *role != QueueRole::Private).map(|role| role.to_string()));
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
