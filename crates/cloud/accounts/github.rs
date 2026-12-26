use std::env;

use reqwest::Method;
use serde::Deserialize;

use crate::{Provider, ProviderError, http::Client};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Identity(Client);

impl Identity {
    pub fn open(request_url: &str, request_token: &str) -> Result<Self, ProviderError> { Client::hosted(Provider::Github, request_url)?.authorized("Bearer", request_token).map(Self) }

    pub fn actions() -> Result<Self, ProviderError> {
        let variable = |name| env::var(name).map_err(ProviderError::sdk(Provider::Github, "read the Actions token request settings"));
        let (url, token) = (variable("ACTIONS_ID_TOKEN_REQUEST_URL")?, variable("ACTIONS_ID_TOKEN_REQUEST_TOKEN")?);
        Self::open(&url, &token)
    }

    pub async fn token(&self, audience: &str) -> Result<String, ProviderError> {
        #[derive(Deserialize)]
        struct Issued {
            value: String,
        }
        let request = self.0.request(Method::GET, [])?.query(&[("audience", audience)]);
        self.0.send(request).await?.decode::<Issued>().map(|issued| issued.value)
    }
}
