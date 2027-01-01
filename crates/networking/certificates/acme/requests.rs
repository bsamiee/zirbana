use core::pin::Pin;
use std::sync::LazyLock;

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use bytes::Bytes;
use http::Request;
use http_body_util::BodyExt;
use instant_acme::{AccountBuilder, BodyWrapper, BytesResponse, CryptoProvider, Error, HttpClient, Problem, SigningKey, SigningKeyProvider};
use jiff::{SignedDuration, Timestamp, fmt::rfc2822::DateTimeParser};
use rcgen::PKCS_ECDSA_P256_SHA256;
use reqwest::header::RETRY_AFTER;
use reqwest::{Body, Client};
use rustls_pki_types::{PrivatePkcs8KeyDer, pem::PemObject};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;
use tokio::task_local;

use super::errors::{ProblemKind, RequestError};
use crate::certificate::{CertificateError, ExternalAccountKey, PrivateKey};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountKey(PrivateKey);

impl AccountKey {
    pub fn generate() -> Result<Self, CertificateError> { PrivateKey::generate_for(&PKCS_ECDSA_P256_SHA256).map(Self) }

    pub(super) fn der(&self) -> Result<PrivatePkcs8KeyDer<'static>, CertificateError> { Ok(PrivatePkcs8KeyDer::from_pem_slice(self.0.expose_secret().as_bytes())?) }
}

struct HeldKey;

impl SigningKeyProvider for HeldKey {
    fn load_key(&self, key: PrivatePkcs8KeyDer<'static>) -> Result<Box<dyn SigningKey>, Error> { CryptoProvider::aws_lc_rs().key_provider.load_key(key) }

    fn generate_key(&self) -> Result<(Box<dyn SigningKey>, PrivatePkcs8KeyDer<'static>), Error> {
        let key = HELD.with(AccountKey::der).map_err(|error| Error::Other(error.into()))?;
        Ok((self.load_key(key.clone_key())?, key))
    }
}

struct Transport(Client);

impl HttpClient for Transport {
    fn request(&self, request: Request<BodyWrapper<Bytes>>) -> Pin<Box<dyn Future<Output = Result<BytesResponse, Error>> + Send>> {
        let client = self.0.clone();
        Box::pin(async move { exchange(&client, request).await.map_err(|error| Error::Other(Box::new(error))) })
    }
}

// --- [VALUES] --------------------------------------------------------------------------

task_local! {
    pub(super) static HELD: AccountKey;
}

pub(super) static PROVIDER: LazyLock<CryptoProvider> = LazyLock::new(|| CryptoProvider { key_provider: &HeldKey, ..*CryptoProvider::aws_lc_rs() });

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn connect(client: &Client) -> Result<AccountBuilder, Error> { instant_acme::Account::builder(Box::new(Transport(client.clone())), &PROVIDER) }

async fn exchange(client: &Client, request: Request<BodyWrapper<Bytes>>) -> Result<BytesResponse, RequestError> {
    let (parts, contents) = http::Response::<Body>::from(client.execute(request.map(Body::wrap).try_into()?).await?).into_parts();
    let contents = contents.collect().await?.to_bytes();
    let refusal = (parts.status.is_client_error() || parts.status.is_server_error()).then(|| {
        let unexplained = Problem { r#type: None, detail: Some(parts.status.to_string()), status: None, subproblems: Vec::new() };
        let retry_at = parts.headers.get(RETRY_AFTER).and_then(|value| retry_at(value.to_str().ok()?.trim(), Timestamp::now()));
        let problem = serde_path_to_error::deserialize(&mut Deserializer::from_slice(&contents)).unwrap_or(unexplained);
        RequestError::Refused { status: parts.status, problem, retry_at }
    });
    match refusal {
        Some(refusal) if !refusal.is_refused_as(&[ProblemKind::BadNonce]) => Err(refusal),
        Some(_) | None => Ok(BytesResponse { parts, body: Box::new(contents) }),
    }
}

fn retry_at(text: &str, now: Timestamp) -> Option<Timestamp> {
    let delay = text.parse().ok().and_then(|seconds| now.checked_add(SignedDuration::from_secs(seconds)).ok());
    delay.or_else(|| DateTimeParser::new().parse_timestamp(text).ok())
}

impl ExternalAccountKey {
    pub(super) fn signer(&self) -> Result<instant_acme::ExternalAccountKey, RequestError> {
        let key = BASE64_URL_SAFE_NO_PAD.decode(self.key.expose_secret().trim_end_matches('='))?;
        Ok(instant_acme::ExternalAccountKey::new(self.id.clone(), PROVIDER.hmac.load_key(&key)))
    }
}
