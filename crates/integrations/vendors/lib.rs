use reqwest::StatusCode;
use sysexits::ExitCode;
use zirbana_document::Name;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Call {
    #[display("Cloudflare's `GET {path}`")]
    Cloudflare { path: String },
    #[display("Doppler's read of the config `{config}` of its project `{project}`")]
    Doppler { project: Name, config: Name },
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum VendorsError {
    #[error("{call} got no whole answer")]
    Sent { call: Call, source: reqwest::Error },
    #[error("{call} answered {status}: {body}")]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} answered JSON this engine cannot read")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("the token reaches {count} accounts of Cloudflare, where the store's bucket sits in the one account it reaches")]
    Accounts { count: usize },
}

impl From<&VendorsError> for ExitCode {
    fn from(value: &VendorsError) -> Self {
        match value {
            VendorsError::Sent { call: _, source } if source.is_builder() => Self::Config,
            VendorsError::Answered { call: _, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, body: _ } => Self::NoPerm,
            VendorsError::Answered { call: Call::Doppler { project: _, config: _ }, status: StatusCode::NOT_FOUND, body: _ } | VendorsError::Accounts { count: _ } => Self::DataErr,
            VendorsError::Sent { call: _, source: _ } | VendorsError::Answered { call: _, status: _, body: _ } => Self::Unavailable,
            VendorsError::Undecoded { call: _, source: _ } => Self::Protocol,
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod cloudflare;
pub mod doppler;
