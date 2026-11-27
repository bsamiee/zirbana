use core::time::Duration;
use std::collections::BTreeMap;

use http::header::{AUTHORIZATION, HeaderValue};
use http::{Request, StatusCode};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use url::form_urlencoded::Serializer;
use zirbana_types::Name;

use crate::fetch::{client, requested};
use crate::{Call, DriverError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn downloaded(project: &str, config: &Name, token: Option<&SecretString>) -> Result<BTreeMap<String, SecretString>, DriverError> {
    #[derive(Deserialize)]
    struct Reasons {
        messages: Vec<String>,
    }
    const DOWNLOAD: &str = "https://api.doppler.com/v3/configs/config/secrets/download";
    const SILENCE: Duration = Duration::from_secs(10);
    let token = token.ok_or_else(|| DriverError::Unset { project: project.to_owned(), config: config.clone() })?;
    let mut bearer = HeaderValue::try_from(format!("Bearer {}", token.expose_secret())).map_err(|source| DriverError::Token { project: project.to_owned(), config: config.clone(), source })?;
    bearer.set_sensitive(true);
    let query = Serializer::new(String::new()).append_pair("project", project).append_pair("config", config.as_ref()).finish();
    let call = Call::Doppler { project: project.to_owned(), config: config.clone() };
    let request = Request::get(format!("{DOWNLOAD}?{query}")).header(AUTHORIZATION, bearer).body(String::new()).map_err(|source| DriverError::Request { call: call.clone(), source })?;
    let answer = requested(&client()?, &call, SILENCE, request).await?;
    if answer.status() != StatusCode::OK {
        let said = match serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(answer.body())) {
            Ok(Reasons { messages }) => messages.join("; "),
            Err(serde_path_to_error::Error { .. }) => String::from_utf8_lossy(answer.body()).into_owned(),
        };
        return Err(DriverError::Answered { call, status: answer.status(), body: said });
    }
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(answer.body())).map_err(|source| DriverError::Undecoded { call, source })
}
