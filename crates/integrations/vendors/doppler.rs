use core::time::Duration;
use std::collections::BTreeMap;

use reqwest::{Client, StatusCode};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use zirbana_document::Name;

use crate::{Call, VendorsError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub struct Downloaded {
    pub docker_auth_config: Option<SecretString>,
    #[serde(flatten)]
    pub names: BTreeMap<String, SecretString>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn downloaded(project: &Name, config: &Name, token: &SecretString) -> Result<Downloaded, VendorsError> {
    #[derive(Deserialize)]
    struct Reasons {
        messages: Vec<String>,
    }
    const DOWNLOAD: &str = "https://api.doppler.com/v3/configs/config/secrets/download";
    const SILENCE: Duration = Duration::from_secs(10);
    let call = Call::Doppler { project: project.clone(), config: config.clone() };
    let sent = |source| VendorsError::Sent { call: call.clone(), source };
    let client = Client::builder().timeout(SILENCE).build().map_err(sent)?;
    let request = client.get(DOWNLOAD).query(&[("project", project.as_ref()), ("config", config.as_ref())]).bearer_auth(token.expose_secret());
    let answer = request.send().await.map_err(sent)?;
    let status = answer.status();
    let body = answer.bytes().await.map_err(sent)?;
    if status != StatusCode::OK {
        let said = match serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&body)) {
            Ok(Reasons { messages }) => messages.join("; "),
            Err(serde_path_to_error::Error { .. }) => String::from_utf8_lossy(&body).into_owned(),
        };
        return Err(VendorsError::Answered { call, status, body: said });
    }
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&body)).map_err(|source| VendorsError::Undecoded { call, source })
}
