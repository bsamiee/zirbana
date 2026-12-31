use std::collections::BTreeMap;
use std::error::Report;

use zirbana::reference::Address;
use zirbana_accounts::http;
use zirbana_certificates::acme::{Account, AccountCredentials, AccountKey};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;

use super::{OpenRotation, Selection};
use crate::network::certificates::account_address;
use crate::operator::Claimed;
use crate::state::work::certificates::{AuthorityAccount, RegisteredAccount};
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Selection<'_> {
    pub(super) async fn account_key(&self) -> Result<(Option<AccountKey>, BTreeMap<Address, String>), DeploymentError> {
        let address = account_address();
        let Some((AuthorityAccount { directory, .. }, _)) = self.state.authority_account().filter(|_| self.includes(&address)) else { return Ok((None, BTreeMap::new())) };
        if self.state.record(&address).and_then(Record::open).is_some() {
            return Ok((None, [(address, "its last change is not finished, which the next `apply` does".to_owned())].into()));
        }
        Ok(match Account::admits_new_keys(&http::client()?, directory).await {
            Ok(()) => (Some(AccountKey::generate()?), BTreeMap::new()),
            Err(error) => (None, [(address, format!("its certificate authority takes no new key at the moment: {}", Report::new(error)))].into()),
        })
    }
}

pub(super) async fn change_key(claimed: &Claimed<'_>, next: Option<&AccountKey>) -> Result<(), DeploymentError> {
    let (Some(next), address) = (next, account_address()) else { return Ok(()) };
    let former = claimed.state().authority_account().map(|(_, credentials)| credentials).filter(|credentials| credentials.key != *next);
    let kept = match former {
        Some(former) => replace(claimed, former, next).await?,
        None => None,
    };
    let revising = OpenRotation::revise(claimed.claim, |rotation| {
        rotation.credentials.account_key = None;
        rotation.progress.addresses.retain(|changed| kept.is_none() || *changed != address);
        rotation.progress.unsupported.extend(kept.map(|reason| (address, reason)));
    });
    revising.await.map(drop)
}

async fn replace(claimed: &Claimed<'_>, former: AccountCredentials, next: &AccountKey) -> Result<Option<String>, DeploymentError> {
    let (address, id) = (account_address(), former.id.clone());
    let replacing = claimed.run.bounded(async || {
        claimed.claim.admit().await?;
        let client = http::client()?;
        Ok::<_, DeploymentError>(async { Account::open(client, former.clone()).await?.replace_key(next).await }.await)
    });
    match replacing.await? {
        Ok(_) => {
            let recording = claimed.claim.record(&address, |record| {
                record.outputs_mut().into_iter().for_each(|outputs| *outputs = Outputs::confidential::<AuthorityAccount>(RegisteredAccount { id: id.clone() }, next.clone()));
            });
            recording.await?;
            Ok(None)
        }
        Err(error) if FailureClass::from(&error).is_transient() => Err(DeploymentError::from(error).during("give the account at the certificate authority its next key").at(address)),
        Err(error) => Ok(Some(format!("its certificate authority refuses the new key, and the former one stays: {}", Report::new(error)))),
    }
}
