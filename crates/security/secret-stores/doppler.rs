use std::borrow::Cow;
use std::collections::BTreeMap;

use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use secrecy::zeroize::Zeroize;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_with::{As, BorrowCow};
use zirbana_accounts::{Provider, ProviderError, http};

use crate::errors::SecretStoreError;

// --- [VALUES] --------------------------------------------------------------------------

const ENDPOINT: &str = "https://api.doppler.com/v3/configs/config/secrets/download";

const PROVIDER: Provider = Provider::Doppler;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    authorization: HeaderValue,
}

impl Client {
    pub fn connect(token: &SecretString) -> Result<Self, ProviderError> { Ok(Self { http: http::client()?, authorization: http::bearer(PROVIDER, token.expose_secret())? }) }

    pub async fn download(&self, project: &str, config: &str) -> Result<BTreeMap<String, SecretString>, SecretStoreError> {
        let request = self.http.get(ENDPOINT).query(&[("project", project), ("config", config), ("format", "json")]).header(AUTHORIZATION, self.authorization.clone());
        let http::Response { call, status, body, .. } = http::send(PROVIDER, request).await?;
        match status {
            StatusCode::OK => {
                let decoded = http::parse::<BTreeMap<String, SecretString>>(&body);
                if let Ok(mut raw) = body.try_into_mut() {
                    raw.as_mut().zeroize();
                }
                let secrets = decoded.map_err(|source| ProviderError::Undecoded { call, source })?;
                let held = |name: &str, requested: &str| secrets.get(name).map_or_else(|| requested.to_owned(), |value| value.expose_secret().to_owned());
                let actual = (held("DOPPLER_PROJECT", project), held("DOPPLER_CONFIG", config));
                (actual.0 == project && actual.1 == config).then_some(secrets).ok_or_else(|| SecretStoreError::OtherScope {
                    provider: PROVIDER,
                    expected: scope(project, config),
                    actual: scope(&actual.0, &actual.1),
                })
            }
            StatusCode::NOT_FOUND => Err(SecretStoreError::Missing { provider: PROVIDER, scope: scope(project, config) }),
            _ => Err(ProviderError::Answered { call, status, body: reasons(&body).unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned()) }.into()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn scope(project: &str, config: &str) -> String { format!("config `{config}` of project `{project}`") }

fn reasons(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Reasons<'body> {
        #[serde(borrow, with = "As::<Vec<BorrowCow>>")]
        messages: Vec<Cow<'body, str>>,
    }

    let said = http::parse::<Reasons<'_>>(body).ok()?.messages.into_iter().filter(|message| !message.is_empty()).collect::<Vec<_>>().join("; ");
    (!said.is_empty()).then_some(said)
}
