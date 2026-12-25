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
        let request = self.0.request(Method::GET, ["configs", "config", "secrets", "download"])?.query(&[("project", project), ("config", config), ("format", "json")]);
        let found: Option<BTreeMap<_, SecretString>> = present(self.0.send(request).await.and_then(Response::decode))?;
        let is_foreign =
            found.iter().flat_map(|held| [(held.get("DOPPLER_PROJECT"), project), (held.get("DOPPLER_CONFIG"), config)]).any(|(held, wanted)| held.is_some_and(|held| held.expose_secret() != wanted));
        (!is_foreign).then_some(found).ok_or_else(|| PROVIDER.refuse(format_args!("config `{config}` of project `{project}`"), "the token belongs to another config"))
    }
}
