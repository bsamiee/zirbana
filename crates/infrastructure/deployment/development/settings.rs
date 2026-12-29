use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use itertools::Itertools;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::task;
use zirbana::project::Document;
use zirbana_filesystem::existing;
use zirbana_provisioning::outputs::Exposed;

use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::accounts::requirements::application_names;
use crate::host::paths::{EngineHome, Location};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Deserialize, Serialize)]
struct Setting {
    since: Timestamp,
    #[serde_as(serialize_as = "Exposed")]
    value: SecretString,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct Settings(BTreeMap<String, Setting>);

impl Settings {
    pub(crate) fn path(home: EngineHome<'_>, project: &str) -> PathBuf { home.path(Location::Settings { project }) }

    pub(crate) async fn read(home: EngineHome<'_>, project: &str) -> Result<Self, DeploymentError> {
        let recorded = existing(fs_err::tokio::read(Self::path(home, project)).await)?;
        Ok(recorded.map(|recorded| zirbana::decoding::read(&recorded)).transpose()?.unwrap_or_default())
    }

    pub(crate) async fn write(&self, home: EngineHome<'_>, project: &str) -> Result<(), DeploymentError> {
        let (path, contents) = (Self::path(home, project), serde_json::to_vec(self)?);
        Ok(task::spawn_blocking(move || zirbana_filesystem::replace(&path, Some(0o600), contents.as_slice())).await.map_err(io::Error::from)??)
    }

    pub(crate) async fn remove(home: EngineHome<'_>, project: &str) -> io::Result<()> { existing(fs_err::tokio::remove_file(Self::path(home, project)).await).map(drop) }

    pub(crate) fn resolve(self, document: &Document, shell: &Secrets, since: Timestamp) -> (Self, Secrets) {
        let supplied = application_names(document).into_iter().filter(|_| shell.is_ambient());
        let own = supplied.filter_map(|name| Some((name.to_string(), Setting { since, value: shell.names.get(name.as_ref())?.clone() })));
        let settings = self.0.into_iter().chain(own).into_grouping_map().max_by_key(|_, setting| setting.since).into_iter().collect::<BTreeMap<_, _>>();
        let values = settings.iter().filter(|_| shell.is_ambient()).map(|(name, setting)| (name.clone(), setting.value.clone()));
        let names = shell.names.iter().map(|(name, value)| (name.clone(), value.clone())).chain(values).collect();
        (Self(settings), Secrets::new(names, shell.is_ambient()))
    }
}
