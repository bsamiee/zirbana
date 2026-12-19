use core::{error, fmt, iter};
use std::collections::HashSet;

use bytes::Bytes;
use futures::{Stream, stream};
use itertools::Itertools;
use reqwest::redirect::Policy;
use reqwest::{Client, Request, RequestBuilder, StatusCode, Url};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sysexits::ExitCode;
use zirbana_document::{Name, Secret, read};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Exchange {
    #[display("could not be built")]
    Token,
    #[display("got no whole answer")]
    Answer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    #[display("DigitalOcean")]
    Digitalocean,
    #[display("AWS")]
    Aws,
    #[display("Azure")]
    Azure,
    #[display("Google Cloud")]
    Google,
    Cloudflare,
    Hostinger,
    Tailscale,
    #[display("NetBird")]
    Netbird,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
pub enum Call {
    #[display("{provider}'s request to {endpoint}")]
    Request { provider: Provider, endpoint: Box<Url> },
    #[display("Cloudflare's `GET {path}`")]
    Cloudflare { path: String },
    #[display("Doppler's read of the config `{config}` of its project `{project}`")]
    Doppler { project: Name, config: Name },
}

impl Call {
    fn request(provider: Provider, endpoint: &Url) -> Self { Self::Request { provider, endpoint: Box::new(endpoint.clone()) } }
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum VendorsError {
    #[error("no HTTPS client starts on this host")]
    Client(#[source] reqwest::Error),
    #[error("{call} {failed}: {source}")]
    Exchange { call: Call, failed: Exchange, source: reqwest::Error },
    #[error("{call} answered {status}{}", fmt::from_fn(|line| if body.is_empty() { Ok(()) } else { write!(line, ": {body}") }))]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} answered JSON this engine cannot read: {source}")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{target} needs {credential}")]
    MissingCredential { target: String, credential: Secret },
    #[error("{target} cannot supply the requested instance. {reason}")]
    Capacity { target: String, reason: String },
    #[error("{provider} did not list {sku} in {location}")]
    MissingOffering { provider: Provider, sku: String, location: String },
    #[error("{provider} returned an invalid pagination link for {endpoint}")]
    Pagination { provider: Provider, endpoint: Url },
    #[error("{provider} failed to {operation}: {}", causes(source.as_ref()))]
    Sdk { provider: Provider, operation: &'static str, source: Box<dyn error::Error + Send + Sync> },
}

impl From<&VendorsError> for ExitCode {
    fn from(value: &VendorsError) -> Self {
        match value {
            VendorsError::Client(_) => Self::Software,
            VendorsError::Exchange { failed: Exchange::Token, .. } | VendorsError::Capacity { .. } | VendorsError::MissingCredential { .. } => Self::Config,
            VendorsError::Answered { status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, .. } => Self::NoPerm,
            VendorsError::Sdk { source, .. }
                if source
                    .downcast_ref::<azure_core::Error>()
                    .and_then(azure_core::Error::http_status)
                    .is_some_and(|status| matches!(status, azure_core::http::StatusCode::Unauthorized | azure_core::http::StatusCode::Forbidden)) =>
                Self::NoPerm,
            VendorsError::Sdk { source, .. }
                if source
                    .downcast_ref::<google_cloud_gax::error::Error>()
                    .and_then(google_cloud_gax::error::Error::http_status_code)
                    .and_then(|status| StatusCode::from_u16(status).ok())
                    .is_some_and(|status| matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) =>
                Self::NoPerm,
            VendorsError::Answered { call: Call::Doppler { .. }, status: StatusCode::NOT_FOUND, .. } | VendorsError::MissingOffering { .. } => Self::DataErr,
            VendorsError::Exchange { call: _, failed: Exchange::Answer, source: _ } | VendorsError::Answered { .. } | VendorsError::Sdk { .. } => Self::Unavailable,
            VendorsError::Undecoded { .. } | VendorsError::Pagination { .. } => Self::Protocol,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn client() -> Result<Client, VendorsError> { Client::builder().https_only(true).redirect(Policy::none()).build().map_err(VendorsError::Client) }

fn causes(source: &(dyn error::Error + 'static)) -> impl fmt::Display { fmt::from_fn(move |line| write!(line, "{}", iter::successors(Some(source), |&cause| cause.source()).format(": "))) }

async fn response(call: &Call, client: Client, request: Request) -> Result<(StatusCode, Bytes), VendorsError> {
    let failed = |source| VendorsError::Exchange { call: call.clone(), failed: Exchange::Answer, source };
    let answer = client.execute(request).await.map_err(failed)?;
    Ok((answer.status(), answer.bytes().await.map_err(failed)?))
}

async fn exchange(call: &Call, builder: RequestBuilder) -> Result<(StatusCode, Bytes), VendorsError> {
    let (client, built) = builder.build_split();
    let request = built.map_err(|source| VendorsError::Exchange { call: call.clone(), failed: Exchange::Token, source })?;
    response(call, client, request).await
}

fn sdk<E: Into<Box<dyn error::Error + Send + Sync>>>(provider: Provider, operation: &'static str) -> impl Fn(E) -> VendorsError {
    move |source| VendorsError::Sdk { provider, operation, source: source.into() }
}

async fn requested<T: DeserializeOwned>(provider: Provider, builder: RequestBuilder) -> Result<T, VendorsError> {
    let (client, built) = builder.build_split();
    let request = built.map_err(sdk(provider, "build API request"))?;
    let call = Call::request(provider, request.url());
    match response(&call, client, request).await? {
        (status, body) if status.is_success() => read(&body).map_err(|source| VendorsError::Undecoded { call, source }),
        (status, body) => Err(VendorsError::Answered { call, status, body: String::from_utf8_lossy(&body).into_owned() }),
    }
}

fn pages<'request, T: DeserializeOwned + 'request>(
    provider: Provider,
    client: &'request Client,
    token: Option<&'request str>,
    first: Url,
    next: fn(&mut T) -> Option<String>,
) -> impl Stream<Item = Result<T, VendorsError>> + 'request {
    stream::try_unfold((Some(first), HashSet::new(), (provider, client, token, next)), async |(url, mut seen, context)| {
        let (target, http, authorization, next_page) = context;
        let Some(url) = url else { return Ok(None) };
        let request = http.get(url.clone());
        let mut page = requested(
            target,
            match authorization {
                Some(credential) => request.bearer_auth(credential),
                None => request,
            },
        )
        .await?;
        let following = next_page(&mut page)
            .map(|link| {
                let followed = url.join(&link).map_err(sdk(target, "decode pagination link"))?;
                (followed.origin() == url.origin() && followed.path() == url.path() && seen.insert(url.clone()) && !seen.contains(&followed))
                    .then_some(followed)
                    .ok_or_else(|| VendorsError::Pagination { provider: target, endpoint: url })
            })
            .transpose()?;
        Ok(Some((page, (following, seen, context))))
    })
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod azure;
pub use credentials::Accounts;

pub mod capacity;
pub mod compute;
mod credentials;
mod digitalocean;
pub mod dns;
pub mod doppler;
pub mod network;
pub mod objects;
pub mod postgres;
