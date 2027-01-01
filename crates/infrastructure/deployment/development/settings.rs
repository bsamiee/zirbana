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
use crate::operator::Context;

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
    pub(crate) async fn read(home: EngineHome<'_>, project: &str) -> Result<Self, DeploymentError> {
        let recorded = existing(fs_err::tokio::read(Self::path(home, project)).await)?;
        Ok(recorded.map(|recorded| zirbana::decoding::read(&recorded)).transpose()?.unwrap_or_default())
    }

    pub(crate) fn path(home: EngineHome<'_>, project: &str) -> PathBuf { home.path(Location::Settings { project }) }

    pub(crate) fn resolve(self, document: &Document, shell: &Secrets, since: Timestamp) -> (Self, Secrets) {
        let supplied = application_names(document).into_iter().filter(|_| shell.is_ambient());
        let own = supplied.filter_map(|name| Some((name.to_string(), Setting { since, value: shell.stated(&name)?.clone() })));
        let settings = self.0.into_iter().chain(own).into_grouping_map().max_by_key(|_, setting| setting.since).into_iter().collect::<BTreeMap<_, _>>();
        let values = settings.iter().filter(|_| shell.is_ambient()).map(|(name, setting)| (name.clone(), setting.value.clone()));
        let names = shell.names.iter().map(|(name, value)| (name.clone(), value.clone())).chain(values).collect();
        (Self(settings), Secrets::new(names, shell.is_ambient()))
    }

    pub(super) async fn settle(context: &Context<'_>, shell: &Secrets) -> Result<Secrets, DeploymentError> {
        let recorded = Self::read(context.home(), &context.project.name).await?;
        let former = serde_json::to_vec(&recorded)?;
        let (settings, secrets) = recorded.resolve(context.document, shell, context.host.started);
        let (path, contents) = (Self::path(context.home(), &context.project.name), serde_json::to_vec(&settings)?);
        if shell.is_ambient() && contents != former {
            task::spawn_blocking(move || zirbana_filesystem::replace(&path, Some(0o600), contents.as_slice())).await.map_err(io::Error::from)??;
        }
        Ok(secrets)
    }

    pub(crate) async fn remove(home: EngineHome<'_>, project: &str) -> io::Result<()> { existing(fs_err::tokio::remove_file(Self::path(home, project)).await).map(drop) }
}
