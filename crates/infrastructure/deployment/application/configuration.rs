use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

use itertools::{Either, Itertools};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::source::Source;
use zirbana::app::{App, Setting};
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::ServiceKind;
use zirbana::names::{Key, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Address, ProcessReference, Segment};
use zirbana::resource::connection::Encoding;
use zirbana::resource::postgres;
use zirbana_docker::Project;
use zirbana_placement::connection::{Access, Bindings};
use zirbana_placement::services::Instance;
use zirbana_telemetry::export::Destinations;

use super::container::hostnames;
use crate::DeploymentError;
use crate::accounts::credentials::{Secret, app_variable};
use crate::accounts::requirements::unset;
use crate::observation::destinations;
use crate::record::Record;
use crate::services::serving;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct Configuration {
    pub(crate) variables: BTreeMap<VariableName, String>,
    pub(crate) site: Option<Vec<u8>>,
    pub(crate) authorities: BTreeMap<String, String>,
    pub(crate) telemetry: Destinations,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn plain<'written>(app: &'written App, environment: Option<&'written Environment>) -> impl Iterator<Item = (&'written Key, &'written postgres::Setting)> {
    let stated = environment.and_then(|environment| environment.overrides.iter().find(|stated| stated.app == app.id));
    app.settings.iter().filter_map(move |(key, setting)| match setting {
        Setting::Plain(default) => Some((key, stated.and_then(|stated| stated.settings.get(key)).unwrap_or(default))),
        Setting::Secret {} => None,
    })
}

pub(crate) fn deployed(
    (document, environment): (&Document, &Environment),
    app: &App,
    (provided, authorities): (Vec<(VariableName, SecretString)>, BTreeMap<String, String>),
    secrets: &BTreeMap<String, SecretString>,
) -> Result<Configuration, DeploymentError> {
    if matches!(app.source, Source::Files(_)) {
        return Ok(Configuration { site: Some(site_configuration(app, Some(environment), provided)?), ..Configuration::default() });
    }
    let provided = provided.into_iter().map(|(name, value)| (name, value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>();
    let stated = settings(app, Some(environment), |key| provided.get(&VariableName::from(key)).cloned())?;
    let telemetry = destinations(document, Some(environment), |secret| secrets.get(secret.as_ref()).map(|held| held.expose_secret().to_owned()))?;
    Ok(Configuration { variables: iter::chain(provided, stated).collect(), site: None, authorities, telemetry })
}

pub(crate) fn local((document, project): (&Document, &Project), app: &App, instances: &[Instance], record: &Record) -> Result<Configuration, DeploymentError> {
    let proxy = instances.iter().find(|instance| instance.category == ServiceKind::ReverseProxy).map(Instance::name);
    let connected = |access, names: &BTreeMap<_, _>| {
        let values = Bindings::new(instances).connect(document, app, &serving(record), access, names);
        values.map_err(DeploymentError::from)
    };
    if matches!(app.source, Source::Files(_)) {
        return Ok(Configuration { site: Some(site_configuration(app, None, connected(Access::Loopback, &BTreeMap::new())?)?), ..Configuration::default() });
    }
    let stated = inherited(app)?.into_iter().map(|(name, value)| match value.into_string() {
        Ok(value) => Ok((name, value)),
        Err(_) => Err(DeploymentError::Unsupported { target: app.id.name().clone(), reason: format!("Docker needs UTF-8 text for `{name}`") }),
    });
    let stated = stated.collect::<Result<Vec<_>, _>>()?;
    let peers = document.apps.iter().flat_map(|peer| peer.processes().map(|(process, _)| ProcessReference { app: peer.id.clone(), process: process.clone() })).collect::<Vec<_>>();
    let names = hostnames(project, peers.iter().map(|peer| (peer, None)));
    let connected = connected(Access::Bridge { proxy }, &names)?.into_iter().map(|(name, value)| (name, value.expose_secret().to_owned()));
    let telemetry = destinations(document, None, |secret| std::env::var(secret.as_ref()).ok())?;
    Ok(Configuration { variables: iter::chain(connected, stated).collect(), telemetry, ..Configuration::default() })
}

fn settings<T: From<String>>(app: &App, environment: Option<&Environment>, secret: impl Fn(&Key) -> Option<T>) -> Result<BTreeMap<VariableName, T>, DeploymentError> {
    let plain = plain(app, environment).map(|(key, value)| (VariableName::from(key), Ok(value.to_string().into())));
    let secrets = app.settings.iter().filter(|(_, setting)| matches!(setting, Setting::Secret {})).map(|(key, _)| (VariableName::from(key), secret(key).ok_or_else(|| unstated(app, key))));
    let (stated, missing): (BTreeMap<_, _>, Vec<_>) = iter::chain(plain, secrets).partition_map(|(name, value)| match value {
        Ok(value) => Either::Left((name, value)),
        Err(refusal) => Either::Right(refusal),
    });
    DeploymentError::all(missing.into_iter().map(DeploymentError::from)).map(|()| stated)
}

pub(crate) fn inherited(app: &App) -> Result<BTreeMap<VariableName, OsString>, DeploymentError> { settings(app, None, |key| std::env::var_os(app_variable(&app.id, key).as_ref())) }

fn unstated(app: &App, key: &Key) -> Refusal { unset(&Secret::Named(app_variable(&app.id, key)), Address::from(&app.id).child(Segment::Setting(key.clone())).into()) }

pub fn site_configuration(app: &App, environment: Option<&Environment>, values: impl IntoIterator<Item = (VariableName, SecretString)>) -> Result<Vec<u8>, DeploymentError> {
    if let Some((key, _)) = app.settings.iter().find(|(_, setting)| matches!(setting, Setting::Secret {})) {
        return Err(Site::from(&app.id).key("settings").key(key).refuse("is a secret, which a file server would publish").into());
    }
    let public =
        app.connections().flat_map(|(_, connection)| connection.fields.into_iter().filter_map(|field| (field.encoding != Encoding::Secret).then_some(field.variable))).collect::<BTreeSet<_>>();
    let stated = plain(app, environment).map(|(key, value)| (VariableName::from(key).to_string(), value.to_string()));
    let published = values.into_iter().filter(|(variable, _)| public.contains(variable)).map(|(variable, value)| (variable.to_string(), value.expose_secret().to_owned()));
    Ok(serde_json::to_vec(&iter::chain(stated, published).collect::<BTreeMap<_, _>>())?)
}
