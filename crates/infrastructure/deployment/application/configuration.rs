use std::collections::{BTreeMap, BTreeSet};

use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::Process;
use zirbana::app::source::Source;
use zirbana::app::{App, Setting};
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::names::{Name, VariableName};
use zirbana::reference::{Address, Segment};
use zirbana_telemetry::export::Destinations;

use crate::DeploymentError;
use crate::observation::{collection, destinations};
use crate::values::{self, LocalValues, Values};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Configuration {
    pub(super) variables: BTreeMap<VariableName, SecretString>,
    pub(super) site: Option<Vec<u8>>,
    pub(super) authorities: BTreeMap<String, String>,
    pub(super) telemetry: Destinations,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn deployed(
    values: Values<'_>,
    app: &App,
    (provided, authorities): (Vec<(VariableName, SecretString)>, BTreeMap<String, String>),
    overrides: BTreeMap<VariableName, SecretString>,
) -> Result<Configuration, DeploymentError> {
    Ok(match app.source {
        Source::Files(_) => Configuration { variables: overrides, site: Some(site_configuration(app, values.environment, provided)?), authorities, telemetry: Destinations::default() },
        Source::Base(_) | Source::Dockerfile(_) | Source::Image(_) => {
            let settings = values.settings(app, |name| values.secrets.get(name.as_ref()).cloned())?;
            let telemetry = values
                .environment
                .and_then(collection::destination)
                .map_or_else(|| destinations(values.document, values.environment, |secret| values.secrets.get(secret.as_ref()).map(|held| held.expose_secret().to_owned())), Ok)?;
            Configuration { variables: provided.into_iter().chain(settings).chain(overrides).collect(), site: None, authorities, telemetry }
        }
    })
}

pub(crate) fn local(local: &LocalValues<'_>, app: &App, (name, process): (&Name, &Process)) -> Result<Configuration, DeploymentError> {
    let owner = Address::from(&app.id).child(Segment::Process(name.clone()));
    let overrides = local.environment(&owner, app.environment(Some(process)))?;
    deployed(local.values, app, (local.app(app)?, BTreeMap::new()), overrides)
}

pub fn site_configuration(app: &App, environment: Option<&Environment>, values: impl IntoIterator<Item = (VariableName, SecretString)>) -> Result<Vec<u8>, DeploymentError> {
    let stated = app.settings.iter().map(|(key, setting)| {
        match setting {
            Setting::Secret { .. } => None,
            Setting::Plain(_) | Setting::Local { .. } => values::plain(environment, app, key, setting),
        }
        .map(|plain| (VariableName::from(key), plain.to_string()))
        .ok_or_else(|| Site::from(&app.id).keys(&["settings", key.as_ref()]).refuse("is a secret, which a file server would publish"))
    });
    let public = app.connections().flat_map(|(_, connection)| connection.fields).filter(|field| field.encoding.is_public()).map(|field| field.variable).collect::<BTreeSet<_>>();
    let published = values.into_iter().filter(|(variable, _)| public.contains(variable)).map(|(variable, value)| Ok((variable, value.expose_secret().to_owned())));
    Ok(serde_json::to_vec(&stated.chain(published).collect::<Result<BTreeMap<_, _>, _>>()?)?)
}
