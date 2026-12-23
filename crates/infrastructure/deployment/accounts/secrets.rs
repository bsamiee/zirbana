use std::collections::BTreeMap;

use secrecy::SecretString;
use zirbana::names::Name;
use zirbana::registry::DOCKER_AUTH_CONFIG;
use zirbana_secret_stores::doppler;

use super::AccountError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Secrets {
    pub docker_auth_config: Option<SecretString>,
    pub names: BTreeMap<String, SecretString>,
}

impl Secrets {
    pub(crate) async fn read(token: &SecretString, project: &Name, config: &Name) -> Result<Self, AccountError> {
        let mut names = doppler::Client::connect(token)?.download(project.as_ref(), config.as_ref()).await?;
        Ok(Self { docker_auth_config: names.remove(DOCKER_AUTH_CONFIG), names })
    }
}
