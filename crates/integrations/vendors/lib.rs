use core::fmt;
use core::time::Duration;

use bytes::Bytes;
use jiff::fmt::friendly::SpanPrinter;
use reqwest::redirect::Policy;
use reqwest::{Client, RequestBuilder, StatusCode};
use sysexits::ExitCode;
use zirbana_document::Name;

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
    #[error("{call} cannot send its token, which holds a byte no HTTP header carries")]
    Token { call: Call, source: reqwest::Error },
    #[error("{call} got no whole answer")]
    Sent { call: Call, source: reqwest::Error },
    #[error("{call} went silent for {}", SpanPrinter::new().unsigned_duration_to_string(.within))]
    Stalled { call: Call, within: Duration },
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
            VendorsError::Token { call: _, source: _ } => Self::Config,
            VendorsError::Answered { call: _, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, body: _ } => Self::NoPerm,
            VendorsError::Answered { call: Call::Doppler { project: _, config: _ }, status: StatusCode::NOT_FOUND, body: _ } | VendorsError::Accounts { count: _ } => Self::DataErr,
            VendorsError::Sent { call: _, source: _ } | VendorsError::Stalled { call: _, within: _ } | VendorsError::Answered { call: _, status: _, body: _ } => Self::Unavailable,
            VendorsError::Undecoded { call: _, source: _ } => Self::Protocol,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn client(silence: Duration) -> Result<Client, VendorsError> {
    Client::builder().https_only(true).redirect(Policy::none()).connect_timeout(silence).read_timeout(silence).build().map_err(VendorsError::Client)
}

async fn exchange(call: &Call, within: Duration, request: RequestBuilder) -> Result<(StatusCode, Bytes), VendorsError> {
    let failed = |source: reqwest::Error| if source.is_timeout() { VendorsError::Stalled { call: call.clone(), within } } else { VendorsError::Sent { call: call.clone(), source } };
    let (client, request) = request.build_split();
    let request = request.map_err(|source| VendorsError::Token { call: call.clone(), source })?;
    let answer = client.execute(request).await.map_err(failed)?;
    let status = answer.status();
    let body = answer.bytes().await.map_err(failed)?;
    Ok((status, body))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod cloudflare;
pub mod doppler;
