use core::time::Duration;

use reqwest::{Client, StatusCode};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use zirbana_document::read;

use crate::{Call, VendorsError};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const API: &str = "https://api.cloudflare.com/client/v4";

pub const REGION: &str = "auto";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub token: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn endpoint(account: &str) -> String { format!("https://{account}.r2.cloudflarestorage.com") }

pub async fn account(token: &SecretString) -> Result<Account, VendorsError> {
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
    async fn called<T>(client: &Client, token: &SecretString, path: &str) -> Result<(StatusCode, Result<T, VendorsError>), VendorsError>
    where T: DeserializeOwned {
        let call = || Call::Cloudflare { path: path.to_owned() };
        let sent = |source| VendorsError::Sent { call: call(), source };
        let answer = client.get(format!("{API}{path}")).bearer_auth(token.expose_secret()).send().await.map_err(sent)?;
        let status = answer.status();
        let body = answer.bytes().await.map_err(sent)?;
        let refused = |reasons: Vec<String>| VendorsError::Answered { call: call(), status, body: reasons.join("; ") };
        let answered = match (status, read::<Answer<T>>(&body)) {
            (StatusCode::OK, Ok(Answer { result: Some(result), errors: _ })) => Ok(result),
            (_, Ok(Answer { result: _, errors })) => Err(refused(errors.into_iter().map(|problem| problem.message).collect())),
            (StatusCode::OK, Err(source)) => return Err(VendorsError::Undecoded { call: call(), source }),
            (_, Err(serde_path_to_error::Error { .. })) => Err(refused(vec![String::from_utf8_lossy(&body).into_owned()])),
        };
        Ok((status, answered))
    }
    const SILENCE: Duration = Duration::from_secs(30);
    let client = Client::builder().timeout(SILENCE).build().map_err(|source| VendorsError::Sent { call: Call::Cloudflare { path: String::new() }, source })?;
    let (_, accounts) = called::<Vec<Identified>>(&client, token, "/accounts").await?;
    let [found] = <[_; 1]>::try_from(accounts?).map_err(|accounts| VendorsError::Accounts { count: accounts.len() })?;
    let verified: Identified = match called(&client, token, "/user/tokens/verify").await? {
        (StatusCode::UNAUTHORIZED, _) => called(&client, token, &format!("/accounts/{}/tokens/verify", found.id)).await?.1?,
        (_, user) => user?,
    };
    Ok(Account { id: found.id, token: verified.id })
}
