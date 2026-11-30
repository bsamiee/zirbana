use core::time::Duration;
use std::collections::BTreeMap;

use reqwest::StatusCode;
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use zirbana_document::{Name, read};

use crate::{Call, VendorsError, client, exchange};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub struct Secrets {
    pub docker_auth_config: Option<SecretString>,
    #[serde(flatten)]
    pub names: BTreeMap<String, SecretString>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn download_secrets(project: &Name, config: &Name, token: &SecretString) -> Result<Secrets, VendorsError> {
    #[derive(Deserialize)]
    struct Reasons {
        messages: Vec<String>,
    }
    const DOWNLOAD: &str = "https://api.doppler.com/v3/configs/config/secrets/download";
    const SILENCE: Duration = Duration::from_secs(10);
    let call = Call::Doppler { project: project.clone(), config: config.clone() };
    let request = client(SILENCE)?.get(DOWNLOAD).query(&[("project", project.as_ref()), ("config", config.as_ref())]).bearer_auth(token.expose_secret());
    let (status, body) = exchange(&call, SILENCE, request).await?;
    if status == StatusCode::OK {
        return read(&body).map_err(|source| VendorsError::Undecoded { call, source });
    }
    let said = match read::<Reasons>(&body) {
        Ok(Reasons { messages }) => messages.join("; "),
        Err(serde_path_to_error::Error { .. }) => String::from_utf8_lossy(&body).into_owned(),
    };
    Err(VendorsError::Answered { call, status, body: said })
}
