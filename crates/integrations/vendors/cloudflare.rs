use core::time::Duration;

use reqwest::{Client, StatusCode};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use zirbana_document::read;

use crate::{Call, VendorsError, client, exchange};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const REGION: &str = "auto";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Token {
    pub id: String,
    pub account: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn endpoint(account: &str) -> String { format!("https://{account}.r2.cloudflarestorage.com") }

pub async fn verify_token(token: &SecretString) -> Result<Token, VendorsError> {
    #[derive(Deserialize)]
    struct Answer<T> {
        result: Option<T>,
        #[serde(default)]
        errors: Vec<Problem>,
    }
    #[derive(Deserialize)]
    struct Problem {
        message: String,
    }
    #[derive(Deserialize)]
    struct Identified {
        id: String,
    }
    async fn called<T>(client: &Client, token: &SecretString, path: String) -> Result<(StatusCode, Result<T, VendorsError>), VendorsError>
    where T: DeserializeOwned {
        const API: &str = "https://api.cloudflare.com/client/v4";
        let request = client.get(format!("{API}{path}")).bearer_auth(token.expose_secret());
        let call = Call::Cloudflare { path };
        let (status, body) = exchange(&call, SILENCE, request).await?;
        let refused = |reasons: Vec<String>| VendorsError::Answered { call: call.clone(), status, body: reasons.join("; ") };
        let answered = match (status, read::<Answer<T>>(&body)) {
            (StatusCode::OK, Ok(Answer { result: Some(result), errors: _ })) => Ok(result),
            (_, Ok(Answer { result: _, errors })) => Err(refused(errors.into_iter().map(|problem| problem.message).collect())),
            (StatusCode::OK, Err(source)) => return Err(VendorsError::Undecoded { call, source }),
            (_, Err(serde_path_to_error::Error { .. })) => Err(refused(vec![String::from_utf8_lossy(&body).into_owned()])),
        };
        Ok((status, answered))
    }
    const SILENCE: Duration = Duration::from_secs(30);
    let client = client(SILENCE)?;
    let (_, accounts) = called::<Vec<Identified>>(&client, token, "/accounts".to_owned()).await?;
    let [account] = <[_; 1]>::try_from(accounts?).map_err(|accounts| VendorsError::Accounts { count: accounts.len() })?;
    let verified: Identified = match called(&client, token, "/user/tokens/verify".to_owned()).await? {
        (StatusCode::UNAUTHORIZED, _) => called(&client, token, format!("/accounts/{}/tokens/verify", account.id)).await?.1?,
        (_, user) => user?,
    };
    Ok(Token { id: verified.id, account: account.id })
}
