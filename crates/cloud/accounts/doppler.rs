use std::collections::BTreeMap;

use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};

use crate::errors::{ProviderError, present};
use crate::http::{self, Response};
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Doppler;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client(http::Client);

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(PROVIDER, "https://api.doppler.com/v3/")?.authorized("Bearer", token).map(Self) }

    pub async fn download(&self, project: &str, config: &str) -> Result<Option<BTreeMap<String, SecretString>>, ProviderError> {
        let request =
            self.0.request(Method::GET, ["configs", "config", "secrets", "download"])?.query(&[("project", project), ("config", config), ("format", "json"), ("include_dynamic_secrets", "false")]);
        let found: Option<BTreeMap<_, SecretString>> = present(self.0.send(request).await.and_then(Response::decode))?;
        let is_foreign = [("DOPPLER_PROJECT", project), ("DOPPLER_CONFIG", config)]
            .into_iter()
            .any(|(key, expected)| found.as_ref().and_then(|values| values.get(key)).is_some_and(|value| value.expose_secret() != expected));
        (!is_foreign).then_some(found).ok_or_else(|| PROVIDER.refuse(format_args!("config `{config}` of project `{project}`"), "the token belongs to another config"))
    }
}
