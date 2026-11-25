//! The account's secret store, read from Doppler.
//!
//! Every value of one config of a Doppler project, read by one `GET` of Doppler's secrets download over HTTPS with no helper program (decision
//! 191, gaps 04.2 01, 02, and 04 of `research/phase-07-plan.md`).

use std::collections::BTreeMap;
use std::io;

use http_body_util::BodyExt as _;
use hyper::header::{AUTHORIZATION, HeaderValue};
use hyper::{Request, StatusCode};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use zirbana_types::Name;

/// What a read of the secret store refuses, or fails at.
#[derive(Debug, thiserror::Error)]
pub enum Unread {
    /// The engine reads Doppler's token from `DOPPLER_TOKEN` of the environment that runs it alone (gap 04.2 02).
    #[error("`DOPPLER_TOKEN` is unset, where it reads the config `{config}` of Doppler's project `{project}`")]
    Token { project: String, config: Name },
    /// Doppler refused the read, with the reason it gave: a project or a config it holds none of, or a token it refuses.
    #[error("Doppler answered {status} to a read of the config `{config}` of its project `{project}`: {reason}")]
    Refused { project: String, config: Name, status: StatusCode, reason: String },
    #[error("Doppler answered a read of the config `{config}` of its project `{project}` with no object of text values")]
    Answer { project: String, config: Name, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(transparent)]
    Query(#[from] serde_urlencoded::ser::Error),
    #[error(transparent)]
    Http(#[from] hyper::http::Error),
    #[error(transparent)]
    Request(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// What Doppler answers a request it refuses.
#[derive(Deserialize)]
struct Reasons {
    messages: Vec<String>,
}

/// Every secret of the config `config` of the Doppler project `project`, by name, read with `token`.
///
/// The variables Doppler adds to each config, `DOPPLER_CONFIG`, `DOPPLER_ENVIRONMENT`, and `DOPPLER_PROJECT`, sit among them. The project is
/// sent as written for Doppler to refuse (decision 191), and a config takes its environment's name (gap 04.2 04). The client trusts this
/// computer's own roots and speaks TLS 1.3 alone, as each fetch does, and the token's header is marked sensitive.
pub async fn downloaded(project: &str, config: &Name, token: Option<&SecretString>) -> Result<BTreeMap<String, SecretString>, Unread> {
    const DOWNLOAD: &str = "https://api.doppler.com/v3/configs/config/secrets/download";
    let token = token.ok_or_else(|| Unread::Token { project: project.to_owned(), config: config.clone() })?;
    let query = serde_urlencoded::to_string([("project", project), ("config", config.as_ref()), ("format", "json")])?;
    let mut bearer = HeaderValue::try_from(format!("Bearer {}", token.expose_secret())).map_err(hyper::http::Error::from)?;
    bearer.set_sensitive(true);
    let https = HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build();
    let client = Client::builder(TokioExecutor::new()).build::<_, String>(https);
    let answer = client.request(Request::get(format!("{DOWNLOAD}?{query}")).header(AUTHORIZATION, bearer).body(String::new())?).await?;
    let status = answer.status();
    let body = answer.into_body().collect().await?.to_bytes();
    if status != StatusCode::OK {
        let reason = match serde_path_to_error::deserialize::<_, Reasons>(&mut serde_json::Deserializer::from_slice(&body)) {
            Ok(Reasons { messages }) => messages.join("; "),
            Err(_) => String::from_utf8_lossy(&body).into_owned(),
        };
        return Err(Unread::Refused { project: project.to_owned(), config: config.clone(), status, reason });
    }
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&body)).map_err(|source| Unread::Answer { project: project.to_owned(), config: config.clone(), source })
}
