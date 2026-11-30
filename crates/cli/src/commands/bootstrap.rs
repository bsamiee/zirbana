use hmac_sha256::Hash;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_document::Name;
use zirbana_state::{Store, bucket, reached};
use zirbana_vendors::cloudflare;

use crate::error::EngineError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn r2(backend: Name, token: &SecretString) -> Result<Store, EngineError> {
    let verified = cloudflare::verify_token(token).await?;
    let (named, secret) = (bucket(&backend), SecretString::from(hex::encode(Hash::hash(token.expose_secret().as_bytes()))));
    Ok(reached(backend, named, cloudflare::endpoint(&verified.account), cloudflare::REGION.to_owned(), verified.id, &secret))
}
