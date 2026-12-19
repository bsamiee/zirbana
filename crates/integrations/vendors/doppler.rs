use std::borrow::Cow;
use std::collections::BTreeMap;

use reqwest::{Client, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_with::{As, BorrowCow};
use tokio::sync::OnceCell;
use zirbana_document::{DOCKER_AUTH_CONFIG, Name, read};

use crate::{Call, VendorsError, client, exchange};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Secrets {
    pub docker_auth_config: Option<SecretString>,
    pub names: BTreeMap<String, SecretString>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn download_secrets(project: &Name, config: &Name, token: &SecretString) -> Result<Secrets, VendorsError> {
    #[derive(Deserialize)]
    struct Reasons<'body> {
        #[serde(borrow, with = "As::<Vec<BorrowCow>>")]
        messages: Vec<Cow<'body, str>>,
    }
    static CLIENT: OnceCell<Client> = OnceCell::const_new();
    let request = CLIENT
        .get_or_try_init(async || client())
        .await?
        .get("https://api.doppler.com/v3/configs/config/secrets/download")
        .query(&[("project", project.as_ref()), ("config", config.as_ref()), ("format", "json")])
        .bearer_auth(token.expose_secret());
    let call = Call::Doppler { project: project.clone(), config: config.clone() };
    match exchange(&call, request).await? {
        (StatusCode::OK, body) => read::<BTreeMap<String, SecretString>>(&body)
            .map(|mut names| Secrets { docker_auth_config: names.remove(DOCKER_AUTH_CONFIG), names })
            .map_err(|source| VendorsError::Undecoded { call, source }),
        (status, body) =>
            Err(VendorsError::Answered { call, status, body: read::<Reasons<'_>>(&body).map_or_else(|_| String::from_utf8_lossy(&body).into_owned(), |reasons| reasons.messages.join("; ")) }),
    }
}
