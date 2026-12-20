use core::num::NonZero;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::machine::{Capacity, StorageDisposition};

use super::{AllocationError, aws, azure, digitalocean, droplet_tag, google, hostinger, incus};
use crate::account::{Accounts, Provider};
use crate::error::{VendorsError, sdk};

// --- [REQUESTS] -------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct OwnedInstance<'target> {
    pub id: &'target str,
    pub immutable_id: &'target str,
    pub allocation: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Adopt,
    Power(bool),
    Resize,
    Retire(StorageDisposition),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", content = "receipt", rename_all = "kebab-case")]
pub enum Receipt {
    Aws(String),
    Azure(azure::Receipt),
    Google(google::Receipt),
    GoogleResource { operation: String, region: Option<String> },
    Digitalocean(digitalocean::ActionReceipt),
    Hostinger { server: NonZero<u64>, action: hostinger::Action },
    Incus(incus::IncusOperation),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completion {
    Pending,
    Finished,
    Expired,
}

impl Completion {
    pub(super) fn from_incus(state: incus::OperationState, operation: Uuid) -> Result<Self, VendorsError> {
        let error = sdk(Provider::Incus, "complete the instance operation");
        match state {
            incus::OperationState::Pending => Ok(Self::Pending),
            incus::OperationState::Complete => Ok(Self::Finished),
            incus::OperationState::Expired => Ok(Self::Expired),
            incus::OperationState::Failed { status, reason } => Err(error(format!("{operation} returned {status}: {reason}"))),
            incus::OperationState::Cancelled => Err(error(format!("{operation} was cancelled"))),
        }
    }

    fn from_monitor(result: Result<bool, VendorsError>) -> Result<Self, VendorsError> {
        match result {
            Err(VendorsError::Sdk { provider: Provider::Azure, ref source, .. })
                if source.downcast_ref::<azure_core::Error>().and_then(azure_core::Error::http_status) == Some(azure_core::http::StatusCode::NotFound) =>
                Ok(Self::Expired),
            Err(VendorsError::Sdk { provider: Provider::Google, ref source, .. })
                if source.downcast_ref::<google_cloud_gax::error::Error>().and_then(google_cloud_gax::error::Error::http_status_code) == Some(reqwest::StatusCode::NOT_FOUND.as_u16()) =>
                Ok(Self::Expired),
            result => result.map(Self::from),
        }
    }
}

impl From<bool> for Completion {
    fn from(finished: bool) -> Self {
        match finished {
            true => Self::Finished,
            false => Self::Pending,
        }
    }
}

// --- [OPERATIONS] -----------------------------------------------------------------------

impl Accounts<'_> {
    pub async fn change(&self, capacity: &Capacity, target: OwnedInstance<'_>, change: Change, operation: Uuid) -> Result<Option<Receipt>, AllocationError> {
        let account = self.scope(capacity.credential_scope());
        let OwnedInstance { id, immutable_id, allocation } = target;
        let rejected = AllocationError::Rejected;
        let unconfirmed = AllocationError::Unconfirmed;
        let owned = || allocation.ok_or_else(|| rejected(capacity_error(capacity, id, "this change requires a provider ownership identity")));
        let same_id = || (id == immutable_id).then_some(()).ok_or_else(|| rejected(capacity_error(capacity, id, "the recorded instance ID disagrees with the target")));
        match capacity {
            Capacity::Aws(spec) => {
                same_id()?;
                let config = account.aws(&spec.region, capacity).await.map_err(rejected)?;
                match change {
                    Change::Adopt => aws::adopt(spec, id, owned()?, config).await,
                    Change::Power(running) => aws::power(spec, (id, owned()?), running, config).await,
                    Change::Resize => aws::resize(spec, (id, owned()?), config).await,
                    Change::Retire(storage) => aws::retire(spec, (id, owned()?), storage, config).await,
                }
                .map(|receipt| receipt.map(Receipt::Aws))
                .map_err(unconfirmed)
            }
            Capacity::Azure(spec) => {
                let manager = account.azure(capacity).await.map_err(rejected)?;
                match change {
                    Change::Adopt => azure::adopt(spec, id, immutable_id, owned()?, manager).await,
                    Change::Power(running) => azure::power(spec, (id, immutable_id, owned()?), running, operation, manager).await,
                    Change::Resize => azure::resize(spec, (id, immutable_id, owned()?), manager).await,
                    Change::Retire(storage) => azure::retire(spec, (id, immutable_id, owned()?), storage, operation, manager).await,
                }
                .map(|receipt| receipt.map(Receipt::Azure))
                .map_err(unconfirmed)
            }
            Capacity::Google(spec) => {
                let instance = immutable_id.parse().map_err(sdk(Provider::Google, "decode the immutable instance ID")).map_err(rejected)?;
                let credential = account.google(capacity).await.map_err(rejected)?;
                match change {
                    Change::Adopt => google::adopt(spec, id, instance, owned()?, credential).await,
                    Change::Power(running) => google::power(spec, (id, instance, owned()?), running, operation, credential).await,
                    Change::Resize => google::resize(spec, (id, instance, owned()?), operation, credential).await,
                    Change::Retire(storage) => google::retire(spec, (id, instance, owned()?), storage, operation, credential).await,
                }
                .map(|receipt| receipt.map(Receipt::Google))
                .map_err(unconfirmed)
            }
            Capacity::Digitalocean(spec) => {
                same_id()?;
                let id = id.parse::<NonZero<u64>>().map_err(sdk(Provider::Digitalocean, "decode the Droplet ID")).map_err(rejected)?;
                let tag = droplet_tag(owned()?);
                let token = account.token(zirbana_document::provider::digitalocean::CREDENTIAL, capacity).map_err(rejected)?;
                match change {
                    Change::Adopt => digitalocean::adopt(id, &tag, token).await.map(|()| None),
                    Change::Power(running) => digitalocean::power(id, running, &tag, token).await.map(|receipt| Some(Receipt::Digitalocean(receipt))),
                    Change::Resize => digitalocean::resize(id, &spec.size, false, &tag, token).await.map(|receipt| Some(Receipt::Digitalocean(receipt))),
                    Change::Retire(StorageDisposition::Delete) => digitalocean::remove(id, &tag, token).await.map(|()| None),
                    Change::Retire(StorageDisposition::Retain) => Err(rejected(capacity_error(capacity, target.id, "removing a Droplet deletes its root disk"))),
                }
            }
            Capacity::Incus(spec) => {
                let identity = owned()?;
                let client = account.incus(spec).map_err(rejected)?;
                let observed = client.observe(id).await.map_err(rejected)?;
                (observed.id == immutable_id).then_some(()).ok_or_else(|| rejected(capacity_error(capacity, id, "the Incus instance identity changed")))?;
                match change {
                    Change::Adopt => client.change(id, identity, incus::InstanceChange::Adopt).await.map(|receipt| receipt.map(Receipt::Incus)),
                    Change::Resize => {
                        let limits = incus::Limits { cpus: spec.cpus, memory_bytes: spec.memory_bytes };
                        client.change(id, identity, incus::InstanceChange::Resize(limits)).await.map(|receipt| receipt.map(Receipt::Incus))
                    }
                    Change::Power(running) => {
                        client.recover(id, identity).await.map_err(rejected)?.ok_or_else(|| rejected(capacity_error(capacity, id, "the Incus instance is absent")))?;
                        let action = match running {
                            true => incus::Power::Start,
                            false => incus::Power::Stop,
                        };
                        client.power(id, action).await.map(|receipt| Some(Receipt::Incus(receipt)))
                    }
                    Change::Retire(StorageDisposition::Delete) => client.remove(id, identity).await.map(|receipt| receipt.map(Receipt::Incus)),
                    Change::Retire(StorageDisposition::Retain) => Err(rejected(capacity_error(capacity, id, "removing an Incus instance deletes its root disk"))),
                }
            }
            Capacity::Hostinger(_) => {
                same_id()?;
                let server = id.parse().map_err(sdk(Provider::Hostinger, "decode the VPS ID")).map_err(rejected)?;
                let token = account.token(zirbana_document::provider::hostinger::CREDENTIAL, capacity).map_err(rejected)?;
                match change {
                    Change::Power(running) => {
                        let power = match running {
                            true => hostinger::Power::Start,
                            false => hostinger::Power::Stop,
                        };
                        hostinger::VpsClient::connect(token).map_err(rejected)?.power(server, power).await.map(|action| Some(Receipt::Hostinger { server, action }))
                    }
                    Change::Resize => Err(rejected(capacity_error(capacity, id, "a Hostinger upgrade requires a catalog price and billing authorization"))),
                    Change::Retire(_) => Err(rejected(capacity_error(capacity, id, "Hostinger exposes renewal control but does not expose immediate VPS retirement"))),
                    Change::Adopt => Err(rejected(capacity_error(capacity, id, "Hostinger does not expose VPS ownership tags"))),
                }
            }
            Capacity::Ssh(_) => Err(rejected(capacity_error(capacity, id, "an SSH connection has no provider lifecycle operations"))),
        }
    }

    pub async fn change_status(&self, capacity: &Capacity, receipt: &Receipt) -> Result<Completion, VendorsError> {
        let account = self.scope(capacity.credential_scope());
        account.scoped_change_status(capacity, receipt).await
    }

    pub(crate) async fn scoped_change_status(&self, capacity: &Capacity, receipt: &Receipt) -> Result<Completion, VendorsError> {
        match (capacity, receipt) {
            (Capacity::Aws(_), Receipt::Aws(_)) => Ok(Completion::Finished),
            (Capacity::Azure(_), Receipt::Azure(receipt)) => Completion::from_monitor(azure::action_ready(receipt, self.azure(capacity).await?).await),
            (Capacity::Google(spec), Receipt::Google(receipt)) => Completion::from_monitor(google::ready(spec, receipt, self.google(capacity).await?).await),
            (Capacity::Google(spec), Receipt::GoogleResource { operation, region }) => {
                let scope = region.as_deref().map_or(google::OperationScope::Global, google::OperationScope::Region);
                Completion::from_monitor(google::operation_ready(&spec.project, scope, operation, self.google(capacity).await?).await)
            }
            (Capacity::Digitalocean(_), Receipt::Digitalocean(receipt)) => {
                let token = self.token(zirbana_document::provider::digitalocean::CREDENTIAL, capacity)?;
                match digitalocean::action(*receipt, token).await? {
                    digitalocean::ActionState::Pending => Ok(Completion::Pending),
                    digitalocean::ActionState::Complete => Ok(Completion::Finished),
                    digitalocean::ActionState::Expired => Ok(Completion::Expired),
                    digitalocean::ActionState::Failed => Err(sdk(Provider::Digitalocean, "complete the Droplet action")(format!("action {} failed", receipt.id))),
                }
            }
            (Capacity::Hostinger(_), Receipt::Hostinger { server, action }) => {
                let token = self.token(zirbana_document::provider::hostinger::CREDENTIAL, capacity)?;
                let observed = hostinger::VpsClient::connect(token)?.action(*server, action.id).await?;
                match observed.as_ref().map(hostinger::Action::phase) {
                    None => Ok(Completion::Expired),
                    Some(hostinger::ActionPhase::Complete) => Ok(Completion::Finished),
                    Some(hostinger::ActionPhase::Pending) => Ok(Completion::Pending),
                    Some(hostinger::ActionPhase::Failed) => Err(sdk(Provider::Hostinger, "complete the VPS action")(format!("VPS {server} action {} failed", action.id))),
                    Some(hostinger::ActionPhase::Unknown) => Err(sdk(Provider::Hostinger, "complete the VPS action")(format!("VPS {server} action {} omitted its state", action.id))),
                }
            }
            (Capacity::Incus(spec), Receipt::Incus(receipt)) => Completion::from_incus(self.incus(spec)?.operation(*receipt).await?, receipt.id),
            _ => Err(VendorsError::Capacity { target: capacity.to_string(), reason: "the machine provider and lifecycle receipt disagree".to_owned() }),
        }
    }

    pub async fn retired(&self, capacity: &Capacity, target: OwnedInstance<'_>) -> Result<bool, VendorsError> {
        let account = self.scope(capacity.credential_scope());
        let OwnedInstance { id, immutable_id, allocation } = target;
        let owner = || allocation.ok_or_else(|| capacity_error(capacity, id, "the retirement identity was not recorded"));
        match capacity {
            Capacity::Aws(spec) if id == immutable_id => aws::retired(spec, (id, owner()?), account.aws(&spec.region, capacity).await?).await,
            Capacity::Azure(spec) => azure::retired(spec, (id, immutable_id, owner()?), account.azure(capacity).await?).await,
            Capacity::Google(spec) => {
                let instance = immutable_id.parse().map_err(sdk(Provider::Google, "decode the immutable instance ID"))?;
                google::retired(spec, (id, instance, owner()?), account.google(capacity).await?).await
            }
            Capacity::Digitalocean(_) if id == immutable_id => {
                let id = id.parse().map_err(sdk(Provider::Digitalocean, "decode the Droplet ID"))?;
                digitalocean::retired(id, account.token(zirbana_document::provider::digitalocean::CREDENTIAL, capacity)?).await
            }
            Capacity::Incus(spec) => match account.incus(spec)?.observe(id).await {
                Err(VendorsError::MissingInstance { provider: Provider::Incus, id: missing }) if missing == id => Ok(true),
                Ok(observed) if observed.id == immutable_id => Ok(false),
                Ok(_) => Err(capacity_error(capacity, id, "the Incus instance identity changed")),
                Err(error) => Err(error),
            },
            _ => Err(capacity_error(capacity, id, "this provider or identity cannot establish retirement")),
        }
    }

    pub async fn adopted(&self, capacity: &Capacity, target: OwnedInstance<'_>) -> Result<bool, VendorsError> {
        let account = self.scope(capacity.credential_scope());
        let OwnedInstance { id, immutable_id, allocation } = target;
        let ownership = allocation.ok_or_else(|| capacity_error(capacity, id, "the adoption identity was not recorded"))?;
        match capacity {
            Capacity::Aws(spec) if id == immutable_id => aws::adopted(spec, id, ownership, account.aws(&spec.region, capacity).await?).await,
            Capacity::Azure(spec) => azure::adopted(spec, id, immutable_id, ownership, account.azure(capacity).await?).await,
            Capacity::Google(spec) => {
                let instance = immutable_id.parse().map_err(sdk(Provider::Google, "decode the immutable instance ID"))?;
                google::adopted(spec, id, instance, ownership, account.google(capacity).await?).await
            }
            Capacity::Digitalocean(_) if id == immutable_id => {
                let id = id.parse().map_err(sdk(Provider::Digitalocean, "decode the Droplet ID"))?;
                digitalocean::adopted(id, &droplet_tag(ownership), account.token(zirbana_document::provider::digitalocean::CREDENTIAL, capacity)?).await
            }
            Capacity::Incus(spec) => {
                let client = account.incus(spec)?;
                (client.observe(id).await?.id == immutable_id).then_some(()).ok_or_else(|| capacity_error(capacity, id, "the Incus instance identity changed"))?;
                client.adopted(id, ownership).await
            }
            _ => Err(capacity_error(capacity, id, "this provider or identity cannot establish adoption")),
        }
    }
}

fn capacity_error(capacity: &Capacity, id: &str, reason: &str) -> VendorsError { VendorsError::Capacity { target: format!("{capacity} instance {id}"), reason: reason.to_owned() } }
