use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::source::Source;
use zirbana::app::{App, Setting};
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Subject};
use zirbana::hosting::ServiceKind;
use zirbana::names::{Key, VariableName};
use zirbana::project::Document;
use zirbana::reference::Owner;
use zirbana_placement::connection::{Access, Bindings};
use zirbana_placement::services::Instance;

use crate::accounts::credentials::{Secret, app_variable};
use crate::accounts::requirements::unset;
use crate::record::Record;
use crate::services::serving;
use crate::{DeploymentError, DriverError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct Configuration {
    pub(crate) variables: BTreeMap<VariableName, String>,
    pub(crate) site: Option<Vec<u8>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn plain<'written>(app: &'written App, environment: Option<&'written Environment>) -> BTreeMap<&'written Key, &'written str> {
    let stated = environment.and_then(|environment| environment.settings.iter().find(|setting| setting.app == app.id));
    let written = app.settings.iter().filter_map(|(key, setting)| match setting {
        Setting::Plain(default) => Some((key, stated.and_then(|stated| stated.values.get(key)).map_or(default.as_str(), String::as_str))),
        Setting::Secret {} => None,
    });
    written.collect()
}

pub(crate) fn deployed(app: &App, environment: &Environment, provided: Vec<(VariableName, SecretString)>) -> Result<Configuration, DeploymentError> {
    if matches!(app.source, Source::Files(_)) {
        return Ok(Configuration { variables: BTreeMap::new(), site: Some(site_configuration(app, Some(environment), provided)?) });
    }
    let provided = provided.into_iter().collect::<BTreeMap<_, _>>();
    let missing = app.settings.iter().filter(|(key, setting)| matches!(setting, Setting::Secret {}) && !provided.contains_key(&VariableName::from(*key))).map(|(key, _)| unstated(app, key));
    NEVec::try_from_vec(missing.collect()).map_or(Ok(()), |missing| Err(DeploymentError::Unset(missing)))?;
    let stated = plain(app, Some(environment)).into_iter().map(|(key, value)| (VariableName::from(key), value.to_owned()));
    Ok(Configuration::from_variables(iter::chain(provided.into_iter().map(|(name, value)| (name, value.expose_secret().to_owned())), stated)))
}

pub(crate) fn local(document: &Document, app: &App, instances: &[Instance], record: &Record) -> Result<Configuration, DeploymentError> {
    let proxy = instances.iter().find(|instance| instance.category == ServiceKind::ReverseProxy).map(Instance::name);
    let connected = |access| {
        let values = Bindings::new(instances).connect(document, app, &serving(record), access, &BTreeMap::new());
        values.map_err(|errors| DeploymentError::Driver(errors.into_nonempty_iter().map(DriverError::from).collect()))
    };
    if matches!(app.source, Source::Files(_)) {
        return Ok(Configuration { variables: BTreeMap::new(), site: Some(site_configuration(app, None, connected(Access::Loopback)?)?) });
    }
    let stated = settings(app)?.into_iter().map(|(name, value)| match value.into_string() {
        Ok(value) => Ok((name, value)),
        Err(_) => Err(DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("Docker needs UTF-8 text for `{name}`") }),
    });
    let stated = stated.collect::<Result<Vec<_>, _>>()?;
    Ok(Configuration::from_variables(iter::chain(connected(Access::Bridge { proxy })?.into_iter().map(|(name, value)| (name, value.expose_secret().to_owned())), stated)))
}

impl Configuration {
    fn from_variables(values: impl IntoIterator<Item = (VariableName, String)>) -> Self { Self { variables: values.into_iter().collect(), site: None } }
}

pub(crate) fn settings(app: &App) -> Result<BTreeMap<VariableName, OsString>, DeploymentError> {
    let (mut values, mut missing) = (BTreeMap::new(), Vec::new());
    for (key, setting) in &app.settings {
        let value = match setting {
            Setting::Plain(value) => Some(OsString::from(value)),
            Setting::Secret {} => std::env::var_os(app_variable(&app.id, key).as_ref()),
        };
        match value {
            Some(value) => drop(values.insert(VariableName::from(key), value)),
            None => missing.push(unstated(app, key)),
        }
    }
    NEVec::try_from_vec(missing).map_or(Ok(values), |missing| Err(DeploymentError::Unset(missing)))
}

fn unstated(app: &App, key: &Key) -> Refusal { unset(&Secret::Named(app_variable(&app.id, key)), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })) }

pub fn site_configuration(app: &App, environment: Option<&Environment>, values: impl IntoIterator<Item = (VariableName, SecretString)>) -> Result<Vec<u8>, DeploymentError> {
    if let Some((key, _)) = app.settings.iter().find(|(_, setting)| matches!(setting, Setting::Secret {})) {
        return Err(DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("cannot publish the secret setting `{key}` from a file server") });
    }
    let public = app.connections().flat_map(|(_, connection)| connection.fields.into_iter().filter_map(|field| (!field.confidential).then_some(field.variable))).collect::<BTreeSet<_>>();
    let stated = plain(app, environment).into_iter().map(|(key, value)| (VariableName::from(key).to_string(), value.to_owned()));
    let published = values.into_iter().filter(|(variable, _)| public.contains(variable)).map(|(variable, value)| (variable.to_string(), value.expose_secret().to_owned()));
    Ok(serde_json::to_vec(&iter::chain(stated, published).collect::<BTreeMap<_, _>>())?)
}
