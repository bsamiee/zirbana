use std::collections::BTreeSet;
use std::error::Report;

use zirbana::reference::Address;
use zirbana_accounts::http;
use zirbana_certificates::acme::{Account, AccountCredentials, AccountKey};
use zirbana_provisioning::record::Record;

use super::{OpenRotation, selects};
use crate::host::Run;
use crate::network::certificates::account_address;
use crate::state::work::Resource;
use crate::state::work::certificates::{AuthorityAccount, RegisteredAccount};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn discover(state: &Snapshot, requested: &BTreeSet<Address>) -> Result<Result<Option<AccountKey>, (Address, String)>, DeploymentError> {
    let address = account_address();
    let Some((AuthorityAccount { directory, .. }, _)) = state.authority_account().filter(|_| selects(requested, &address)) else { return Ok(Ok(None)) };
    if state.record(&address).and_then(Record::open).is_some() {
        return Ok(Err((address, "its last change is not finished, which the next `apply` does".to_owned())));
    }
    Ok(match Account::admits_new_keys(&http::client()?, directory).await {
        Ok(()) => Ok(Some(AccountKey::generate()?)),
        Err(error) => Err((address, format!("its certificate authority takes no new key at the moment: {}", Report::new(error)))),
    })
}

pub(super) async fn change_key(run: &Run, claim: &Claim) -> Result<(), DeploymentError> {
    let (state, address) = (claim.state(), account_address());
    let Some(next) = OpenRotation::recorded(&state).ok_or(OpenRotation::ABSENT)?.credentials.account_key else { return Ok(()) };
    let former = state.authority_account().map(|(_, credentials)| credentials).filter(|credentials| credentials.key != next);
    let kept = match former {
        Some(former) => replace(run, claim, former, &next).await?,
        None => None,
    };
    let revising = OpenRotation::revise(claim, |rotation| {
        rotation.credentials.account_key = None;
        rotation.progress.addresses.retain(|changed| kept.is_none() || *changed != address);
        rotation.progress.unsupported.extend(kept.map(|reason| (address, reason)));
    });
    revising.await
}

async fn replace(run: &Run, claim: &Claim, former: AccountCredentials, next: &AccountKey) -> Result<Option<String>, DeploymentError> {
    let (address, id) = (account_address(), former.id.clone());
    let replacing = run.bounded(async || {
        claim.admit().await?;
        let client = http::client()?;
        Ok::<_, DeploymentError>(async { Account::open(client, former.clone()).await?.replace_key(next).await }.await)
    });
    match replacing.await? {
        Ok(_) => {
            let recording = claim.record(&address, |record| {
                record.outputs_mut().into_iter().for_each(|outputs| *outputs = AuthorityAccount::complete(RegisteredAccount { id: id.clone() }, next.clone()));
            });
            recording.await?;
            Ok(None)
        }
        Err(error) if FailureClass::from(&error).is_transient() => Err(DeploymentError::from(error).during("give the account at the certificate authority its next key").at(address)),
        Err(error) => Ok(Some(format!("its certificate authority refuses the new key, and the former one stays: {}", Report::new(error)))),
    }
}
