use std::error::Report;
use std::io::ErrorKind;

use zirbana::names::Email;
use zirbana::reference::{Address, Segment};
use zirbana::route::ExternalAccount;
use zirbana_accounts::http;
use zirbana_certificates::acme::{Account, AccountCredentials, AccountKey, ExternalAccountKey, RequestError};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;

use super::Enrollment;
use crate::DeploymentError;
use crate::accounts::credentials::Secret;
use crate::accounts::{AccountError, Accounts};
use crate::errors::refused;
use crate::state::Snapshot;
use crate::state::work::certificates::{AuthorityAccount, RegisteredAccount};
use crate::state::work::{Infrastructure, Resource, Settled};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

pub(crate) fn account_address() -> Address { Address::from(Segment::Ingress).child(Segment::Certificate) }

impl Snapshot {
    pub(crate) fn authority_account(&self) -> Option<(&AuthorityAccount, AccountCredentials)> {
        let record = self.record(&account_address())?;
        let account = AuthorityAccount::work(&record.current.as_ref()?.work)?;
        let (id, key) = (record.outputs_of::<AuthorityAccount>()?.id.clone(), record.secrets_of::<AuthorityAccount>()?.clone());
        Some((account, AccountCredentials { directory: account.directory.clone(), id, key }))
    }
}

// --- [CREDENTIALS]

impl Accounts {
    pub(crate) fn external_account(&self, ExternalAccount { id, key }: &ExternalAccount) -> Result<ExternalAccountKey, AccountError> {
        let missing = || AccountError::MissingCredential { target: format!("the account `{id}` at the certificate authority"), credential: Secret::Named(key.clone()) };
        Ok(ExternalAccountKey { id: id.to_string(), key: self.credentials.names.get(key.as_ref()).cloned().ok_or_else(missing)? })
    }
}

// --- [REGISTRATION]

impl Enrollment<'_> {
    pub(super) async fn account(&self) -> Result<&Account, DeploymentError> {
        let opening = self.account.get_or_try_init(async || {
            let (state, address) = (self.claim.state(), account_address());
            let is_settled = state.record(&address).and_then(Record::open).is_none();
            let registered = state.authority_account().filter(|_| is_settled).map(|(_, credentials)| credentials);
            let credentials = registered.ok_or_else(|| refused(&address, "is not registered yet, or its key is being replaced, and no order goes on before that is done"))?;
            Ok::<_, DeploymentError>(Account::open(http::client()?, credentials).await?)
        });
        opening.await
    }

    pub(crate) async fn register(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (change, state) = (step.change, self.claim.state());
        let wanted = AuthorityAccount::work(&change.work).ok_or_else(|| refused(&change.address, "asks for no account"))?;
        let AccountCredentials { id, key, .. } = match state.authority_account() {
            Some((account, credentials)) if account.is_same_account(wanted) && account.contact == wanted.contact => credentials,
            Some((account, credentials)) if account.is_same_account(wanted) => {
                step.admit().await?;
                let account = Account::open(http::client()?, credentials).await?;
                step.bounded(account.set_contacts(&[&mailbox(&wanted.contact)])).await??;
                account.credentials().clone()
            }
            former => {
                let registered = self.create(wanted, step).await?;
                if let Some((AuthorityAccount { directory, .. }, credentials)) = former {
                    let ended = step.bounded(deactivated(credentials)).await?;
                    ended.unwrap_or_else(|error| tracing::warn!(%directory, error = %Report::new(error), "the account at the former authority stays, as that authority did not end it"));
                }
                registered
            }
        };
        Ok(AuthorityAccount::complete(RegisteredAccount { id }, key))
    }

    async fn create(&self, AuthorityAccount { directory, contact, external }: &AuthorityAccount, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<AccountCredentials, DeploymentError> {
        let accounts = self.operator.supplier_accounts().await?;
        let binding = external.as_ref().map(|external| accounts.external_account(external)).transpose()?;
        let key = Self::next_key(step).await?;
        step.admit().await?;
        let account = step.bounded(Account::register(http::client()?, directory, &key, &[&mailbox(contact)], binding.as_ref())).await??;
        Ok(account.credentials().clone())
    }

    async fn next_key(step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<AccountKey, DeploymentError> {
        let kept = step.secrets().and_then(AuthorityAccount::secrets).cloned();
        match kept {
            Some(key) => Ok(key),
            None => {
                let key = AccountKey::generate()?;
                step.keep_secrets(AuthorityAccount::into_secrets(key.clone())).await?;
                Ok(key)
            }
        }
    }
}

// --- [REMOVAL]

pub(crate) async fn deactivate(state: &Snapshot, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    if let Some((_, credentials)) = state.authority_account() {
        step.admit().await?;
        step.bounded(deactivated(credentials)).await??;
    }
    Ok(Outputs::default())
}

async fn deactivated(credentials: AccountCredentials) -> Result<(), DeploymentError> {
    let ending = async { Account::open(http::client()?, credentials).await?.deactivate().await.map_err(DeploymentError::from) };
    match ending.await {
        Err(error) if error.find::<RequestError>().is_some_and(|refusal| refusal.kind() == ErrorKind::PermissionDenied) => Ok(()),
        ended => ended,
    }
}

fn mailbox(contact: &Email) -> String { format!("mailto:{contact}") }
