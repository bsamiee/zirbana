use std::collections::{BTreeMap, BTreeSet};

use heck::AsUpperCamelCase;
use zirbana_document::application::{App, Need, Setting};
use zirbana_document::application::source::Source;
use zirbana_document::catalog::{Member, Property, secret};
use zirbana_document::names::{Key, Name, VariableName};
use zirbana_document::service::{QueueRole, Request};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PropertyType<T = ()> {
    Text,
    Port,
    Word(T),
    Flag,
}

impl PropertyType<Member> {
    const fn read(property: Property, member: Option<Member>) -> Option<Self> {
        Some(match property {
            Property::Port => Self::Port,
            Property::Store => match member {
                Some(member) => Self::Word(member),
                None => return None,
            },
            Property::Tls => Self::Flag,
            Property::Host
            | Property::User
            | Property::Password
            | Property::Database
            | Property::Url
            | Property::PoolUrl
            | Property::Endpoint
            | Property::Region
            | Property::Bucket
            | Property::AccessKeyId
            | Property::SecretAccessKey
            | Property::Prefix
            | Property::Name
            | Property::App
            | Property::ReadUrl
            | Property::From
            | Property::Issuer
            | Property::DiscoveryUrl
            | Property::JwksUrl
            | Property::Audience
            | Property::ClientId
            | Property::ClientSecret
            | Property::Callback
            | Property::Scopes => Self::Text,
        })
    }

    pub(crate) const fn kind(self) -> PropertyType {
        match self {
            Self::Text => PropertyType::Text,
            Self::Port => PropertyType::Port,
            Self::Word(_) => PropertyType::Word(()),
            Self::Flag => PropertyType::Flag,
        }
    }
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const RESOURCES_HEADING: &str = "--- [RESOURCES] -----------------------------------------------------------------------";

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct PropertyBinding<'app> {
    pub(crate) property: Property,
    pub(crate) variable: &'app VariableName,
    pub(crate) read: PropertyType<Member>,
    pub(crate) hidden: bool,
}

pub(crate) struct SettingBinding<'app> {
    pub(crate) key: &'app Key,
    pub(crate) variable: VariableName,
    pub(crate) hidden: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) struct Access<'app> {
    pub(crate) needs: Vec<(&'app Key, Need<'app>)>,
    pub(crate) settings: Vec<SettingBinding<'app>>,
    pub(crate) readers: BTreeSet<PropertyType>,
}

impl<'app> From<&'app App> for Access<'app> {
    fn from(app: &'app App) -> Self {
        let needs = app.given().collect::<Vec<_>>();
        let settings = settings(app).collect::<Vec<_>>();
        let readers = needs.iter().flat_map(|(_, need)| valued(need)).map(|binding| binding.read.kind());
        let readers = readers.chain((!settings.is_empty()).then_some(PropertyType::Text)).collect();
        Self { needs, settings, readers }
    }
}

pub(crate) fn valued<'need>(need: &'need Need<'_>) -> impl Iterator<Item = PropertyBinding<'need>> {
    need.variables.iter().filter_map(|&(property, ref variable)| Some(PropertyBinding { property, variable, read: PropertyType::read(property, need.member)?, hidden: secret(property) }))
}

fn settings(app: &App) -> impl Iterator<Item = SettingBinding<'_>> {
    app.settings.iter().filter_map(|(key, setting)| {
        let hidden = matches!(setting, Setting::Secret);
        (!hidden || !matches!(app.source, Source::Files(_))).then(|| SettingBinding { key, variable: VariableName::from(key), hidden })
    })
}

#[expect(clippy::expect_used, reason = "A request holds text, numbers, words, and UTF-8 folders alone, each of which JSON writes")]
pub(crate) fn fixture(need: &Need<'_>) -> Option<String> {
    (!matches!(need.request.as_ref(), Request::Process(_))).then(|| serde_json::to_string(need.request.as_ref()).expect("a request in its document form"))
}

pub(crate) fn record(need: &Need<'_>) -> String {
    let category = AsUpperCamelCase(need.category.to_string());
    let role = need.client_type.map(|client| client.to_string()).or_else(|| need.request.queue_role().filter(|role| *role != QueueRole::Private).map(|role| role.to_string()));
    role.map_or_else(|| category.to_string(), |role| format!("{category}{}", AsUpperCamelCase(role)))
}

pub(crate) fn records<'needs, 'app>(needs: &'needs [(&Key, Need<'app>)]) -> BTreeMap<String, &'needs Need<'app>> { needs.iter().map(|(_, need)| (record(need), need)).collect() }

pub(crate) fn unread(app: &Name, faults: &str) -> String { format!("app {app} cannot read its resources: {faults}: start it with `zirbana exec {app} -- <command>`") }

pub(crate) fn unset(variable: &str) -> String { format!("{variable} is not set") }

pub(crate) fn malformed(variable: &str, value: &str, form: &str) -> String { format!("{variable} holds {value}, not {form}") }

pub(crate) const fn form(read: PropertyType) -> Option<&'static str> {
    match read {
        PropertyType::Port => Some("a port from 1 to 65535"),
        PropertyType::Flag => Some("true or false"),
        PropertyType::Text | PropertyType::Word(()) => None,
    }
}
