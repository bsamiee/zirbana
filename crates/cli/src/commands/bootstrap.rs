use hmac_sha256::Hash;
use rusty_s3::{Bucket, BucketError, Credentials, UrlStyle};
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_document::Name;
use zirbana_state::{Store, bucket, reached};
use zirbana_vendors::cloudflare;

use crate::error::EngineError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn r2(backend: Name, token: &SecretString) -> Result<Store, EngineError> {
    let verified = cloudflare::verify_token(token).await?;
    let name = bucket(&backend);
    let endpoint = cloudflare::endpoint(&verified.account).parse().map_err(BucketError::from);
    let state = endpoint.and_then(|located| Bucket::new(located, UrlStyle::Path, name.clone(), cloudflare::REGION)).map_err(|source| EngineError::BucketEndpoint { bucket: name, source })?;
    let secret = hex::encode(Hash::hash(token.expose_secret().as_bytes()));
    Ok(reached(backend, state, Credentials::new(verified.id, secret))?)
}
