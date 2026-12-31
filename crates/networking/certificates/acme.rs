use http::Request;
use instant_acme::{BodyWrapper, Error, Key, NewAccount, RevocationRequest};
use reqwest::Client;
use reqwest::header::USER_AGENT;
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;

use self::requests::{HELD, PROVIDER, connect, exchange};
use crate::certificate::{Certificate, ExternalAccountKey};

// --- [MODULES] -------------------------------------------------------------------------

mod errors;
mod orders;
mod renewal;
mod requests;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountCredentials {
    pub directory: String,
    pub id: String,
    pub key: AccountKey,
}

#[derive(Clone, derive_more::Debug)]
#[debug("Account({})", credentials.id)]
pub struct Account {
    client: Client,
    credentials: AccountCredentials,
    session: instant_acme::Account,
}

impl Account {
    // --- [REGISTRATION]

    pub async fn register(client: Client, directory: &str, key: &AccountKey, contacts: &[&str], binding: Option<&ExternalAccountKey>) -> Result<Self, RequestError> {
        let session = match existing(&client, directory, key).await? {
            Some(session) => session,
            None => {
                let (account, binding) = (NewAccount { contact: contacts, terms_of_service_agreed: true, only_return_existing: false }, binding.map(ExternalAccountKey::signer).transpose()?);
                HELD.scope(key.clone(), connect(&client)?.create(&account, directory.to_owned(), binding.as_ref())).await?.0
            }
        };
        Ok(Self { client, credentials: AccountCredentials { directory: directory.to_owned(), id: session.id().to_owned(), key: key.clone() }, session })
    }

    pub async fn open(client: Client, credentials: AccountCredentials) -> Result<Self, RequestError> {
        let AccountCredentials { directory, id, key } = &credentials;
        let session = connect(&client)?.from_parts(id.clone(), key.der()?, directory.clone()).await?;
        Ok(Self { client, credentials, session })
    }

    pub const fn credentials(&self) -> &AccountCredentials { &self.credentials }

    pub fn profiles(&self) -> impl Iterator<Item = &str> { self.session.profiles().map(|profile| profile.name) }

    // --- [CHANGES]

    pub async fn admits_new_keys(client: &Client, directory: &str) -> Result<(), RequestError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Directory {
            key_change: Option<String>,
        }
        let agent = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
        let request = Request::get(directory).header(USER_AGENT, agent).body(BodyWrapper::default()).map_err(Error::from)?;
        let contents = exchange(client, request).await?.body.into_bytes().await.map_err(Error::Other)?;
        let Directory { key_change } = serde_path_to_error::deserialize(&mut Deserializer::from_slice(&contents)).map_err(|error| Error::Other(error.into()))?;
        key_change.map(drop).ok_or_else(|| RequestError::Unsupported("change of an account's key".to_owned()))
    }

    pub async fn replace_key(&self, key: &AccountKey) -> Result<Self, RequestError> {
        let AccountCredentials { directory, id, .. } = &self.credentials;
        let session = match existing(&self.client, directory, key).await?.filter(|session| session.id() == id) {
            Some(session) => session,
            None => {
                Self::admits_new_keys(&self.client, directory).await?;
                let mut session = self.session.clone();
                HELD.scope(key.clone(), session.update_key_with_provider(&PROVIDER)).await.map(drop)?;
                session
            }
        };
        Ok(Self { client: self.client.clone(), credentials: AccountCredentials { key: key.clone(), ..self.credentials.clone() }, session })
    }

    pub async fn set_contacts(&self, contacts: &[&str]) -> Result<(), RequestError> { Ok(self.session.update_contacts(contacts).await?) }

    pub async fn revoke(&self, certificate: &Certificate, reason: Option<RevocationReason>) -> Result<(), RequestError> {
        Ok(self.session.revoke(&RevocationRequest { certificate: &certificate.leaf, reason }).await?)
    }

    pub async fn deactivate(self) -> Result<(), RequestError> {
        match self.session.deactivate().await.map_err(RequestError::from) {
            Err(RequestError::Refused { problem, .. }) if matches!(problem.kind, Some(ProblemKind::AccountDoesNotExist | ProblemKind::Unauthorized)) => Ok(()),
            ended => ended,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn existing(client: &Client, directory: &str, key: &AccountKey) -> Result<Option<instant_acme::Account>, RequestError> {
    let held = (Key::from_pkcs8_der(key.der()?, &PROVIDER)?, key.der()?.into());
    match connect(client)?.from_key(held, directory.to_owned()).await.map_err(RequestError::from) {
        Err(RequestError::Refused { problem, .. }) if matches!(problem.kind, Some(ProblemKind::AccountDoesNotExist | ProblemKind::ExternalAccountRequired)) => Ok(None),
        known => Ok(Some(known?.0)),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use errors::{Problem, ProblemKind, RequestError};
pub use instant_acme::{LetsEncrypt, RevocationReason};
pub use orders::{Order, Progress};
pub use renewal::{Basis, CertificateId, Renewal};
pub use requests::AccountKey;
