use std::collections::{BTreeMap, BTreeSet};

use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::Process;
use zirbana::app::source::Source;
use zirbana::names::{Name, VariableName};
use zirbana_docker::networks::SharedNetwork;

use crate::DeploymentError;
use crate::definition::values::{FileInput, Inputs, LocalValues, Suppliers, Values};
use crate::development::telemetry::container_endpoint;
use crate::observation::{destinations, session_exporter};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Configuration {
    pub(super) variables: BTreeMap<String, SecretString>,
    pub(super) files: Vec<FileInput>,
    pub(super) site: Option<Vec<u8>>,
    pub(super) exporter: Vec<(String, String)>,
    pub(super) session: Option<SessionOrigin>,
    pub(super) networks: BTreeSet<SharedNetwork>,
}

impl Configuration {
    pub(crate) fn joining(self, networks: BTreeSet<SharedNetwork>) -> Self { Self { networks, ..self } }
}

#[derive(Debug, Clone)]
pub(crate) struct SessionOrigin {
    pub id: Uuid,
    pub revision: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn deployed(values: Values<'_>, app: &App, process: (&Name, &Process), provided: Vec<(VariableName, SecretString)>, suppliers: &impl Suppliers) -> Result<Configuration, DeploymentError> {
    let provided = provided.into_iter().map(|(name, value)| (name.to_string(), value));
    Ok(match app.source {
        Source::Files(_) => {
            let site = values.reader(app).resolve(suppliers)?.variables.into_iter().chain(provided).map(|(name, value)| (name, value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>();
            let Inputs { variables, files } = values.environment(app, process).resolve(suppliers)?;
            Configuration { variables, files, site: Some(serde_json::to_vec(&site)?), exporter: Vec::new(), session: None, networks: BTreeSet::new() }
        }
        Source::Base(_) | Source::Dockerfile(_) | Source::Image(_) => {
            let exporter = destinations(values.document, values.environment, |name| values.secrets.get(name.as_ref()))?.variables().collect();
            let Inputs { variables, files } = values.process(app, process).resolve(suppliers)?;
            Configuration { variables: provided.chain(variables).collect(), files, site: None, exporter, session: None, networks: BTreeSet::new() }
        }
    })
}

pub(crate) fn local(local: &LocalValues<'_>, app: &App, process: (&Name, &Process), session: Option<SessionOrigin>) -> Result<Configuration, DeploymentError> {
    let configuration = deployed(local.values, app, process, local.app(app)?, local)?;
    let exporter = session_exporter(configuration.exporter, container_endpoint(), configuration.variables.keys().map(String::as_str));
    Ok(Configuration { exporter, session, ..configuration })
}
