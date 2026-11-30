use core::time::Duration;
use std::collections::BTreeMap;

use http::header::{AUTHORIZATION, HeaderValue};
use http::{Request, StatusCode};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use url::form_urlencoded::Serializer;
use zirbana_document::Name;
use zirbana_store::{client, requested};

use crate::{Call, DriverError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub struct Downloaded {
    pub docker_auth_config: Option<SecretString>,
    #[serde(flatten)]
    pub names: BTreeMap<String, SecretString>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn downloaded(project: &Name, config: &Name, token: &SecretString) -> Result<Downloaded, DriverError> {
    #[derive(Deserialize)]
    struct Reasons {
        messages: Vec<String>,
    }
    const DOWNLOAD: &str = "https://api.doppler.com/v3/configs/config/secrets/download";
    const SILENCE: Duration = Duration::from_secs(10);
    let call = Call::Doppler { project: project.clone(), config: config.clone() };
    let mut bearer = HeaderValue::try_from(format!("Bearer {}", token.expose_secret())).map_err(|source| DriverError::Token { call: call.clone(), source })?;
    bearer.set_sensitive(true);
    let query = Serializer::new(String::new()).append_pair("project", project.as_ref()).append_pair("config", config.as_ref()).finish();
    let request = Request::get(format!("{DOWNLOAD}?{query}")).header(AUTHORIZATION, bearer).body(String::new()).map_err(|source| DriverError::Request { call: call.clone(), source })?;
    let answer = requested(&client()?, SILENCE, request).await.map_err(|source| DriverError::Sent { call: call.clone(), source })?;
    if answer.status() != StatusCode::OK {
        let said = match serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(answer.body())) {
            Ok(Reasons { messages }) => messages.join("; "),
            Err(serde_path_to_error::Error { .. }) => String::from_utf8_lossy(answer.body()).into_owned(),
        };
        return Err(DriverError::Answered { call, status: answer.status(), body: said });
    }
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(answer.body())).map_err(|source| DriverError::Undecoded { call, source })
}
