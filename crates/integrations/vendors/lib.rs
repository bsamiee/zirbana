use core::fmt;

use bytes::Bytes;
use reqwest::redirect::Policy;
use reqwest::{Client, RequestBuilder, StatusCode};
use sysexits::ExitCode;
use zirbana_document::Name;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Exchange {
    #[display("cannot send its token, which holds a byte no HTTP header carries")]
    Token,
    #[display("got no whole answer")]
    Answer,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
pub enum Call {
    #[display("Cloudflare's `GET {path}`")]
    Cloudflare { path: String },
    #[display("Doppler's read of the config `{config}` of its project `{project}`")]
    Doppler { project: Name, config: Name },
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum VendorsError {
    #[error("no HTTPS client starts on this host")]
    Client(#[source] reqwest::Error),
    #[error("{call} {failed}")]
    Exchange { call: Call, failed: Exchange, source: reqwest::Error },
    #[error("{call} answered {status}{}", fmt::from_fn(|line| if body.is_empty() { Ok(()) } else { write!(line, ": {body}") }))]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} answered JSON this engine cannot read")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("the token reaches {count} accounts of Cloudflare, where the store's bucket sits in the one account it reaches")]
    Accounts { count: usize },
}

impl From<&VendorsError> for ExitCode {
    fn from(value: &VendorsError) -> Self {
        match value {
            VendorsError::Client(_) => Self::Software,
            VendorsError::Exchange { call: _, failed: Exchange::Token, source: _ } => Self::Config,
            VendorsError::Answered { call: Call::Cloudflare { path: _ } | Call::Doppler { project: _, config: _ }, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, body: _ } => Self::NoPerm,
            VendorsError::Answered { call: Call::Doppler { project: _, config: _ }, status: StatusCode::NOT_FOUND, body: _ } | VendorsError::Accounts { count: _ } => Self::DataErr,
            VendorsError::Exchange { call: _, failed: Exchange::Answer, source: _ }
            | VendorsError::Answered { call: Call::Cloudflare { path: _ } | Call::Doppler { project: _, config: _ }, status: _, body: _ } => Self::Unavailable,
            VendorsError::Undecoded { call: _, source: _ } => Self::Protocol,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn client() -> Result<Client, VendorsError> { Client::builder().https_only(true).redirect(Policy::none()).build().map_err(VendorsError::Client) }

async fn exchange(call: &Call, request: RequestBuilder) -> Result<(StatusCode, Bytes), VendorsError> {
    let failed = |failed| move |source| VendorsError::Exchange { call: call.clone(), failed, source };
    let (client, request) = request.build_split();
    let request = request.map_err(failed(Exchange::Token))?;
    let answer = client.execute(request).await.map_err(failed(Exchange::Answer))?;
    let status = answer.status();
    let body = answer.bytes().await.map_err(failed(Exchange::Answer))?;
    Ok((status, body))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod cloudflare;
pub mod doppler;
