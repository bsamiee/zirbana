use std::borrow::Cow;
use std::collections::BTreeMap;

use reqwest::StatusCode;
use secrecy::zeroize::Zeroize;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_with::{As, BorrowCow};
use zirbana_document::names::Name;
use zirbana_document::registry::DOCKER_AUTH_CONFIG;
use zirbana_document::wire::read;

use crate::error::{Call, VendorsError};
use crate::http::{client, exchange};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Secrets {
    pub docker_auth_config: Option<SecretString>,
    pub names: BTreeMap<String, SecretString>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[derive(Debug)]
pub struct Config {
    pub project: Name,
    pub name: Name,
}

impl Config {
    pub async fn download(&self, token: &SecretString) -> Result<Secrets, VendorsError> {
        #[derive(Deserialize)]
        struct Reasons<'body> {
            #[serde(borrow, with = "As::<Vec<BorrowCow>>")]
            messages: Vec<Cow<'body, str>>,
        }
        let Self { project, name: config } = self;
        let request = client()?
            .get("https://api.doppler.com/v3/configs/config/secrets/download")
            .query(&[("project", project.as_ref()), ("config", config.as_ref()), ("format", "json")])
            .bearer_auth(token.expose_secret());
        let call = Call::Doppler { project: project.clone(), config: config.clone() };
        match exchange(&call, request).await? {
            (status @ StatusCode::OK, body) => {
                let decoded = read::<BTreeMap<String, SecretString>>(&body);
                if let Ok(mut raw) = body.try_into_mut() {
                    raw.as_mut().zeroize();
                }
                let mut names = decoded.map_err(|source| VendorsError::Undecoded { call: call.clone(), source })?;
                let mismatch = [("DOPPLER_PROJECT", project.as_ref()), ("DOPPLER_CONFIG", config.as_ref())]
                    .into_iter()
                    .filter_map(|(key, expected)| {
                        names
                            .get(key)
                            .map(ExposeSecret::expose_secret)
                            .filter(|&actual| actual != expected)
                            .map(|actual| format!("{key} was `{actual}`, expected `{expected}`"))
                    })
                    .collect::<Vec<_>>();
                mismatch
                    .is_empty()
                    .then(|| Secrets { docker_auth_config: names.remove(DOCKER_AUTH_CONFIG), names })
                    .ok_or_else(|| VendorsError::Answered { call, status, body: mismatch.join("; ") })
            }
            (status, body) => {
                let said = read::<Reasons<'_>>(&body)
                    .ok()
                    .and_then(|reasons| {
                        let joined = reasons.messages.into_iter().filter(|message| !message.is_empty()).collect::<Vec<_>>().join("; ");
                        (!joined.is_empty()).then_some(joined)
                    })
                    .unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
                Err(VendorsError::Answered { call, status, body: said })
            }
        }
    }
}
