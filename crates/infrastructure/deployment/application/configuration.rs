use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use secrecy::{ExposeSecret, SecretString};
use zirbana::app::App;
use zirbana::app::process::Process;
use zirbana::app::source::Source;
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::names::{Name, VariableName};
use zirbana::reference::{Address, Segment};
use zirbana::resource::connection::Encoding;
use zirbana_telemetry::export::Destinations;

use crate::DeploymentError;
use crate::observation::{collection, destinations};
use crate::values::{self, LocalValues, Values};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct Configuration {
    pub(crate) variables: BTreeMap<VariableName, SecretString>,
    pub(crate) site: Option<Vec<u8>>,
    pub(crate) authorities: BTreeMap<String, String>,
    pub(crate) telemetry: Destinations,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn deployed(
    values: Values<'_>,
    app: &App,
    (provided, authorities): (Vec<(VariableName, SecretString)>, BTreeMap<String, String>),
    overrides: BTreeMap<VariableName, SecretString>,
) -> Result<Configuration, DeploymentError> {
    if matches!(app.source, Source::Files(_)) {
        return Ok(Configuration { variables: overrides, site: Some(site_configuration(app, values.environment, provided)?), authorities, ..Configuration::default() });
    }
    let settings = values.settings(app, |name| values.secrets.get(name.as_ref()).cloned())?;
    let telemetry = values
        .environment
        .and_then(collection::destination)
        .map_or_else(|| destinations(values.document, values.environment, |secret| values.secrets.get(secret.as_ref()).map(|held| held.expose_secret().to_owned())), Ok)?;
    Ok(Configuration { variables: provided.into_iter().chain(settings).chain(overrides).collect(), site: None, authorities, telemetry })
}

pub(crate) fn local(local: &LocalValues<'_>, app: &App, (name, process): (&Name, &Process)) -> Result<Configuration, DeploymentError> {
    let owner = Address::from(&app.id).child(Segment::Process(name.clone()));
    let overrides = local.environment(&owner, app.environment(Some(process)))?;
    deployed(local.values, app, (local.app(app)?, BTreeMap::new()), overrides)
}

pub fn site_configuration(app: &App, environment: Option<&Environment>, values: impl IntoIterator<Item = (VariableName, SecretString)>) -> Result<Vec<u8>, DeploymentError> {
    if let Some((key, _)) = app.secrets().next() {
        return Err(Site::from(&app.id).key("settings").key(key).refuse("is a secret, which a file server would publish").into());
    }
    let public =
        app.connections().flat_map(|(_, connection)| connection.fields.into_iter().filter_map(|field| (field.encoding != Encoding::Secret).then_some(field.variable))).collect::<BTreeSet<_>>();
    let stated = app.settings.iter().filter_map(|(key, setting)| Some((VariableName::from(key).to_string(), values::plain(environment, app, key, setting)?.to_string())));
    let published = values.into_iter().filter(|(variable, _)| public.contains(variable)).map(|(variable, value)| (variable.to_string(), value.expose_secret().to_owned()));
    Ok(serde_json::to_vec(&iter::chain(stated, published).collect::<BTreeMap<_, _>>())?)
}
