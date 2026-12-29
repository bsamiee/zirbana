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
        let Some(response) = present(self.0.send(request).await.and_then(Response::accepted))? else { return Ok(None) };
        let resource = core::fmt::from_fn(|out| write!(out, "config `{config}` of project `{project}`"));
        let values = response.secret_payload::<BTreeMap<String, SecretString>>(&resource)?;
        match ["DOPPLER_PROJECT", "DOPPLER_CONFIG"].map(|key| values.get(key).map(SecretString::expose_secret)) {
            [Some(owner), Some(name)] if (owner, name) == (project, config) => Ok(Some(values)),
            [Some(_), Some(_)] => Err(PROVIDER.refuse(resource, "the token belongs to another config")),
            _ => Err(ProviderError::Unusable { provider: PROVIDER, defect: "an incomplete config identity", resource: resource.to_string() }),
        }
    }
}
