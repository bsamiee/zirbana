use std::collections::BTreeMap;

use reqwest::{Method, StatusCode};
use secrecy::zeroize::Zeroize;
use secrecy::{ExposeSecret, SecretString};
use zirbana_accounts::{Provider, ProviderError, http};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Doppler;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client(http::Client);

impl Client {
    pub fn connect(token: &SecretString) -> Result<Self, ProviderError> { http::Client::hosted(PROVIDER, "https://api.doppler.com/v3/")?.authorized("Bearer", token.expose_secret()).map(Self) }

    pub async fn download(&self, project: &str, config: &str) -> Result<Option<BTreeMap<String, SecretString>>, ProviderError> {
        let request = self.0.request(Method::GET, ["configs", "config", "secrets", "download"])?.query(&[("project", project), ("config", config), ("format", "json")]);
        let response = self.0.send(request).await?;
        if response.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let body = response.body.clone();
        let decoded = response.decode::<BTreeMap<String, SecretString>>();
        if let Ok(mut raw) = body.try_into_mut() {
            raw.as_mut().zeroize();
        }
        let secrets = decoded?;
        let is_scope = [("DOPPLER_PROJECT", project), ("DOPPLER_CONFIG", config)].into_iter().all(|(name, requested)| secrets.get(name).is_none_or(|held| held.expose_secret() == requested));
        is_scope.then_some(Some(secrets)).ok_or_else(|| ProviderError::configuration(PROVIDER, format_args!("config `{config}` of project `{project}`"), "the token belongs to another config"))
    }
}
