use std::collections::BTreeMap;

use secrecy::SecretString;
use zirbana::names::Name;
use zirbana_registry::AuthConfig;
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
        let absent = || AccountError::Unavailable { target: format!("Doppler config `{config}` of project `{project}`"), missing: "secrets the token reads" };
        let mut names = doppler::Client::connect(token)?.download(project.as_ref(), config.as_ref()).await?.ok_or_else(absent)?;
        Ok(Self { docker_auth_config: names.remove(AuthConfig::VARIABLE), names })
    }
}
