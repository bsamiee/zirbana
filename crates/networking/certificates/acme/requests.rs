use core::pin::Pin;
use core::time::Duration;

use aws_lc_rs::hmac;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use backon::{ConstantBuilder, Retryable};
use bytes::Bytes;
use data_encoding::BASE64URL_NOPAD;
use http::response::Parts;
use http_body_util::BodyExt;
use instant_acme::{BodyWrapper, BytesResponse, Error, HttpClient, NewAccount, Problem};
use jiff::{SignedDuration, Timestamp, fmt::rfc2822::DateTimeParser};
use rcgen::PKCS_ECDSA_P256_SHA256;
use reqwest::header::{CONTENT_TYPE, LOCATION, RETRY_AFTER, USER_AGENT};
use reqwest::{Body, Client, RequestBuilder, Response};
use rustls_pki_types::{PrivatePkcs8KeyDer, pem::PemObject};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;

use super::AccountCredentials;
use super::errors::{ProblemKind, RequestError};
use crate::certificate::{CertificateError, PrivateKey};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [KEYS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountKey(PrivateKey);

impl AccountKey {
    pub fn generate() -> Result<Self, CertificateError> { PrivateKey::generate_for(&PKCS_ECDSA_P256_SHA256).map(Self) }

    pub(super) fn der(&self) -> Result<PrivatePkcs8KeyDer<'static>, CertificateError> { Ok(PrivatePkcs8KeyDer::from_pem_slice(self.0.expose_secret().as_bytes())?) }

    fn pair(&self) -> Result<EcdsaKeyPair, RequestError> {
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, self.der()?.secret_pkcs8_der());
        Ok(pair.map_err(|_| Error::KeyRejected)?)
    }
}

#[derive(Debug, Clone)]
pub struct ExternalAccountKey {
    pub id: String,
    pub key: SecretString,
}

// --- [SIGNATURES]

#[derive(Serialize)]
struct Jwk {
    crv: &'static str,
    kty: &'static str,
    #[serde(rename = "x")]
    abscissa: String,
    #[serde(rename = "y")]
    ordinate: String,
}

impl From<&EcdsaKeyPair> for Jwk {
    fn from(pair: &EcdsaKeyPair) -> Self {
        let (_, coordinates) = pair.public_key().as_ref().split_at(1);
        let (abscissa, ordinate) = coordinates.split_at(32);
        Self { crv: "P-256", kty: "EC", abscissa: BASE64URL_NOPAD.encode(abscissa), ordinate: BASE64URL_NOPAD.encode(ordinate) }
    }
}

#[derive(Serialize)]
enum Signer<'account> {
    #[serde(rename = "jwk")]
    Key(Jwk),
    #[serde(rename = "kid")]
    Account(&'account str),
}

#[derive(Serialize)]
struct Header<'request> {
    alg: &'static str,
    #[serde(flatten)]
    signer: Signer<'request>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonce: Option<&'request str>,
    url: &'request str,
}

#[derive(Serialize)]
struct Signed {
    protected: String,
    payload: String,
    signature: String,
}

impl Signed {
    fn new(header: &Header<'_>, payload: &impl Serialize, sign: impl FnOnce(&[u8]) -> Result<Vec<u8>, Error>) -> Result<Self, Error> {
        let [protected, payload] = [serde_json::to_vec(header)?, serde_json::to_vec(payload)?].map(|part| BASE64URL_NOPAD.encode(&part));
        let signature = BASE64URL_NOPAD.encode(&sign(format!("{protected}.{payload}").as_bytes())?);
        Ok(Self { protected, payload, signature })
    }

    fn by_account(pair: &EcdsaKeyPair, signer: Signer<'_>, nonce: Option<&str>, url: &str, payload: &impl Serialize) -> Result<Self, Error> {
        let sign = |text: &[u8]| pair.sign(&SystemRandom::new(), text).map(|signature| signature.as_ref().to_vec()).map_err(|_| Error::Crypto);
        Self::new(&Header { alg: "ES256", signer, nonce, url }, payload, sign)
    }

    fn by_external_account(ExternalAccountKey { id, key }: &ExternalAccountKey, url: &str, payload: &Jwk) -> Result<Self, RequestError> {
        let key = hmac::Key::new(hmac::HMAC_SHA256, &BASE64URL_NOPAD.decode(key.expose_secret().trim_end_matches('=').as_bytes())?);
        Ok(Self::new(&Header { alg: "HS256", signer: Signer::Account(id), nonce: None, url }, payload, |text| Ok(hmac::sign(&key, text).as_ref().to_vec()))?)
    }
}

// --- [AUTHORITIES]

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Registration<'request> {
    #[serde(flatten)]
    account: &'request NewAccount<'request>,
    #[serde(skip_serializing_if = "Option::is_none")]
    external_account_binding: Option<Signed>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KeyChange<'request> {
    account: &'request str,
    old_key: Jwk,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Directory {
    new_nonce: String,
    new_account: String,
    key_change: Option<String>,
}

pub(super) struct Authority<'client> {
    client: &'client Client,
    directory: Directory,
}

impl<'client> Authority<'client> {
    pub(super) async fn open(client: &'client Client, directory: &str) -> Result<Self, RequestError> {
        let (_, contents) = send(client.get(directory)).await?;
        let directory = serde_path_to_error::deserialize(&mut Deserializer::from_slice(&contents)).map_err(|error| Error::Other(error.into()))?;
        Ok(Self { client, directory })
    }

    pub(super) async fn account(&self, key: &AccountKey, account: &NewAccount<'_>, binding: Option<&ExternalAccountKey>) -> Result<String, RequestError> {
        let (pair, url) = (key.pair()?, &self.directory.new_account);
        let external_account_binding = binding.map(|binding| Signed::by_external_account(binding, url, &Jwk::from(&pair))).transpose()?;
        let registration = Registration { account, external_account_binding };
        let answer = self.post(url, |nonce| Signed::by_account(&pair, Signer::Key(Jwk::from(&pair)), Some(nonce), url, &registration)).await?;
        let location = answer.headers.get(LOCATION).and_then(|location| location.to_str().ok());
        Ok(location.ok_or(Error::Str("URL of the account"))?.to_owned())
    }

    pub(super) async fn existing(&self, key: &AccountKey) -> Result<Option<String>, RequestError> {
        let existing = NewAccount { contact: &[], terms_of_service_agreed: true, only_return_existing: true };
        match self.account(key, &existing, None).await {
            Ok(id) => Ok(Some(id)),
            Err(RequestError::Refused { problem, .. }) if matches!(problem.kind, Some(ProblemKind::AccountDoesNotExist | ProblemKind::ExternalAccountRequired)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn key_change(&self) -> Result<&str, RequestError> { self.directory.key_change.as_deref().ok_or_else(|| RequestError::Unsupported("change of an account's key".to_owned())) }

    pub(super) async fn change_key(&self, AccountCredentials { id, key: former, .. }: &AccountCredentials, key: &AccountKey) -> Result<(), RequestError> {
        let url = self.key_change()?;
        let (former, next) = (former.pair()?, key.pair()?);
        let change = KeyChange { account: id, old_key: Jwk::from(&former) };
        let change = Signed::by_account(&next, Signer::Key(Jwk::from(&next)), None, url, &change)?;
        self.post(url, |nonce| Signed::by_account(&former, Signer::Account(id), Some(nonce), url, &change)).await.map(drop)
    }

    async fn post(&self, url: &str, sign: impl Fn(&str) -> Result<Signed, Error>) -> Result<Parts, RequestError> {
        (|| self.attempt(url, &sign)).retry(ConstantBuilder::new().with_delay(Duration::ZERO)).when(RequestError::rejects_nonce).await
    }

    async fn attempt(&self, url: &str, sign: &impl Fn(&str) -> Result<Signed, Error>) -> Result<Parts, RequestError> {
        let (fresh, _) = send(self.client.head(&self.directory.new_nonce)).await?;
        let nonce = fresh.headers.get("replay-nonce").and_then(|nonce| nonce.to_str().ok()).ok_or(Error::Str("nonce"))?;
        let contents = serde_json::to_vec(&sign(nonce)?).map_err(Error::from)?;
        send(self.client.post(url).header(CONTENT_TYPE, "application/jose+json").body(contents)).await.map(|(answer, _)| answer)
    }
}

pub(super) struct Transport(pub(super) Client);

impl HttpClient for Transport {
    fn request(&self, request: http::Request<BodyWrapper<Bytes>>) -> Pin<Box<dyn Future<Output = Result<BytesResponse, Error>> + Send>> {
        let client = self.0.clone();
        Box::pin(async move { exchange(&client, request).await.map_err(|error| Error::Other(Box::new(error))) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn exchange(client: &Client, request: http::Request<BodyWrapper<Bytes>>) -> Result<BytesResponse, RequestError> {
    let (parts, contents) = read(client.execute(request.map(Body::wrap).try_into()?).await?).await?;
    let refusal = refusal(&parts, &contents).filter(|error| !error.rejects_nonce());
    refusal.map_or_else(|| Ok(BytesResponse { parts, body: Box::new(contents) }), Err)
}

async fn send(request: RequestBuilder) -> Result<(Parts, Bytes), RequestError> {
    let request = request.header(USER_AGENT, concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")));
    let (parts, contents) = read(request.send().await?).await?;
    refusal(&parts, &contents).map_or(Ok((parts, contents)), Err)
}

async fn read(response: Response) -> Result<(Parts, Bytes), RequestError> {
    let (parts, contents) = http::Response::<Body>::from(response).into_parts();
    Ok((parts, contents.collect().await?.to_bytes()))
}

fn refusal(Parts { status, headers, .. }: &Parts, contents: &[u8]) -> Option<RequestError> {
    (status.is_client_error() || status.is_server_error()).then(|| {
        let unexplained = Problem { r#type: None, detail: Some(status.to_string()), status: None, subproblems: Vec::new() };
        let retry_at = headers.get(RETRY_AFTER).and_then(|value| retry_at(value.to_str().ok()?.trim(), Timestamp::now()));
        RequestError::refused(*status, serde_path_to_error::deserialize(&mut Deserializer::from_slice(contents)).unwrap_or(unexplained), retry_at)
    })
}

fn retry_at(text: &str, now: Timestamp) -> Option<Timestamp> {
    let delay = text.parse().ok().and_then(|seconds| now.checked_add(SignedDuration::from_secs(seconds)).ok());
    delay.or_else(|| DateTimeParser::new().parse_timestamp(text).ok())
}
