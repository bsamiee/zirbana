use instant_acme::{NewAccount, RevocationRequest};
use reqwest::Client;
use serde::{Deserialize, Serialize};

use self::requests::{Authority, Transport};
use crate::certificate::Certificate;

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
    pub async fn register(client: Client, directory: &str, key: &AccountKey, contacts: &[&str], binding: Option<&ExternalAccountKey>) -> Result<Self, RequestError> {
        let authority = Authority::open(&client, directory).await?;
        let known = match binding {
            Some(_) => authority.existing(key).await?,
            None => None,
        };
        let id = match known {
            Some(id) => id,
            None => authority.account(key, &NewAccount { contact: contacts, terms_of_service_agreed: true, only_return_existing: false }, binding).await?,
        };
        Self::open(client, AccountCredentials { directory: directory.to_owned(), id, key: key.clone() }).await
    }

    pub async fn open(client: Client, credentials: AccountCredentials) -> Result<Self, RequestError> {
        let AccountCredentials { directory, id, key } = &credentials;
        let builder = instant_acme::Account::builder_with_http(Box::new(Transport(client.clone())));
        let session = builder.from_parts(id.clone(), key.der()?, directory.clone()).await?;
        Ok(Self { client, credentials, session })
    }

    #[must_use]
    pub const fn credentials(&self) -> &AccountCredentials { &self.credentials }

    pub fn profiles(&self) -> impl Iterator<Item = &str> { self.session.profiles().map(|profile| profile.name) }

    pub async fn admits_new_keys(client: &Client, directory: &str) -> Result<(), RequestError> { Authority::open(client, directory).await?.key_change().map(drop) }

    pub async fn replace_key(&self, key: &AccountKey) -> Result<Self, RequestError> {
        let authority = Authority::open(&self.client, &self.credentials.directory).await?;
        match authority.existing(key).await? {
            Some(id) if id == self.credentials.id => (),
            Some(_) | None => authority.change_key(&self.credentials, key).await?,
        }
        Self::open(self.client.clone(), AccountCredentials { key: key.clone(), ..self.credentials.clone() }).await
    }

    pub async fn set_contacts(&self, contacts: &[&str]) -> Result<(), RequestError> { Ok(self.session.update_contacts(contacts).await?) }

    pub async fn revoke(&self, certificate: &Certificate, reason: Option<RevocationReason>) -> Result<(), RequestError> {
        Ok(self.session.revoke(&RevocationRequest { certificate: &certificate.leaf, reason }).await?)
    }

    pub async fn deactivate(self) -> Result<(), RequestError> { Ok(self.session.deactivate().await?) }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use errors::{Problem, ProblemKind, RequestError};
pub use instant_acme::{LetsEncrypt, RevocationReason};
pub use orders::{Order, OrderRequest, Progress};
pub use renewal::{Basis, CertificateId, Renewal};
pub use requests::{AccountKey, ExternalAccountKey};
