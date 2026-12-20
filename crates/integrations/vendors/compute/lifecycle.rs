use core::num::NonZero;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::machine::{Capacity, StorageDisposition};

use super::{AzureReceipt, DigitalOceanAction, Ec2AssetReceipt, Ec2Change, GoogleReceipt, aws, azure, digitalocean, droplet_tag, google, hostinger, incus};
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
    PrepareRetirement(StorageDisposition),
    Retire(StorageDisposition),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", content = "receipt", rename_all = "kebab-case")]
pub enum Receipt {
    Aws(String),
    AwsChange(Ec2Change),
    AwsAsset(Ec2AssetReceipt),
    Azure(AzureReceipt),
    Google(GoogleReceipt),
    GoogleResource { operation: String, region: Option<String> },
    Digitalocean(DigitalOceanAction),
    Hostinger { server: NonZero<u64>, action: hostinger::Action },
    Incus(incus::OperationId),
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

    pub(crate) fn from_monitor(result: Result<bool, VendorsError>) -> Result<Self, VendorsError> {
        match result {
            Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => Ok(Self::Expired),
            result => result.map(Self::from),
        }
    }
}

impl From<bool> for Completion {
    fn from(finished: bool) -> Self { if finished { Self::Finished } else { Self::Pending } }
}

// --- [OPERATIONS] -----------------------------------------------------------------------

impl Accounts {
    pub async fn change(&self, capacity: &Capacity, target: OwnedInstance<'_>, change: Change, operation: Uuid) -> Result<Option<Receipt>, VendorsError> {
        let account = self.scope(capacity.credential_scope());
        let OwnedInstance { id, immutable_id, allocation } = target;

        let require_allocation = || allocation.ok_or_else(|| capacity_error(capacity, id, "this change requires a provider ownership identity"));
        let same_id = || (id == immutable_id).then_some(()).ok_or_else(|| capacity_error(capacity, id, "the recorded instance ID disagrees with the target"));
        match capacity {
            Capacity::Aws(spec) => {
                same_id()?;
                let owner = require_allocation()?;
                let config = account.aws(&spec.region, capacity).await?;
                match change {
                    Change::Adopt => aws::adopt(spec, id, owner, config).await,
                    Change::Power(running) => aws::power(spec, (id, owner), running, config).await,
                    Change::Resize => aws::resize(spec, (id, owner), config).await,
                    Change::PrepareRetirement(storage) => aws::prepare_retirement(spec, (id, owner), storage, config).await,
                    Change::Retire(storage) => aws::retire(spec, (id, owner), storage, config).await,
                }
                .map(|receipt| receipt.map(Receipt::AwsChange))
            }
            Capacity::Azure(spec) => {
                let owner = require_allocation()?;
                let manager = account.azure(capacity).await?;
                match change {
                    Change::Adopt => azure::adopt(spec, id, immutable_id, owner, operation, manager).await,
                    Change::Power(running) => azure::power(spec, (id, immutable_id, owner), running, operation, manager).await,
                    Change::Resize => azure::resize(spec, (id, immutable_id, owner), operation, manager).await,
                    Change::PrepareRetirement(storage) => azure::prepare_retirement(spec, (id, immutable_id, owner), storage, operation, manager).await,
                    Change::Retire(storage) => azure::retire(spec, (id, immutable_id, owner), storage, operation, manager).await,
                }
                .map(|receipt| receipt.map(Receipt::Azure))
            }
            Capacity::Google(spec) => {
                let owner = require_allocation()?;
                let instance = immutable_id.parse().map_err(sdk(Provider::Google, "decode the immutable instance ID"))?;
                let credential = account.google(capacity).await?;
                match change {
                    Change::Adopt => google::adopt(spec, id, instance, owner, operation, credential).await,
                    Change::Power(running) => google::power(spec, (id, instance, owner), running, operation, credential).await,
                    Change::Resize => google::resize(spec, (id, instance, owner), operation, credential).await,
                    Change::PrepareRetirement(storage) => google::prepare_retirement(spec, (id, instance, owner), storage, operation, credential).await,
                    Change::Retire(storage) => google::retire(spec, (id, instance, owner), storage, operation, credential).await,
                }
                .map(|receipt| receipt.map(Receipt::Google))
            }
            Capacity::Digitalocean(spec) => {
                let retain_error = || capacity_error(capacity, target.id, "removing a Droplet deletes its root disk");
                match change {
                    Change::PrepareRetirement(StorageDisposition::Retain) | Change::Retire(StorageDisposition::Retain) => Err(retain_error()),
                    other => {
                        same_id()?;
                        let droplet = id.parse::<NonZero<u64>>().map_err(sdk(Provider::Digitalocean, "decode the Droplet ID"))?;
                        let tag = droplet_tag(require_allocation()?);
                        match other {
                            Change::Adopt => digitalocean::adopt(droplet, &tag, &account.digitalocean(capacity)?).await.map(|()| None),
                            Change::Power(running) => digitalocean::power(droplet, running, &tag, &account.digitalocean(capacity)?).await.map(|receipt| receipt.map(Receipt::Digitalocean)),
                            Change::Resize => digitalocean::resize(droplet, &spec.size, false, &tag, &account.digitalocean(capacity)?).await.map(|receipt| receipt.map(Receipt::Digitalocean)),
                            Change::PrepareRetirement(StorageDisposition::Delete) => Ok(None),
                            Change::Retire(StorageDisposition::Delete) => digitalocean::remove(droplet, &tag, &account.digitalocean(capacity)?).await.map(|()| None),
                            Change::PrepareRetirement(StorageDisposition::Retain) | Change::Retire(StorageDisposition::Retain) => Err(retain_error()),
                        }
                    }
                }
            }
            Capacity::Incus(spec) => match change {
                Change::PrepareRetirement(StorageDisposition::Retain) | Change::Retire(StorageDisposition::Retain) =>
                    Err(capacity_error(capacity, id, "removing an Incus instance deletes its root disk")),
                Change::Power(running) => {
                    require_allocation()?;
                    let action = if running { incus::Power::Start } else { incus::Power::Stop };
                    account.incus(spec)?.power(target, action).await.map(|receipt| receipt.map(Receipt::Incus))
                }
                Change::Adopt => {
                    let identity = require_allocation()?;
                    let client = account.incus(spec)?;
                    require_incus(capacity, &client, id, immutable_id).await?;
                    client.change(id, identity, incus::InstanceChange::Adopt).await.map(|receipt| receipt.map(Receipt::Incus))
                }
                Change::Resize => {
                    let identity = require_allocation()?;
                    let client = account.incus(spec)?;
                    require_incus(capacity, &client, id, immutable_id).await?;
                    let limits = incus::Limits { cpus: spec.cpus, memory_bytes: spec.memory_bytes };
                    client.change(id, identity, incus::InstanceChange::Resize(limits)).await.map(|receipt| receipt.map(Receipt::Incus))
                }
                Change::PrepareRetirement(StorageDisposition::Delete) => {
                    let identity = require_allocation()?;
                    let client = account.incus(spec)?;
                    if incus_present(capacity, &client, id, immutable_id).await? { client.recover(id, identity).await.map(|_| None) } else { Ok(None) }
                }
                Change::Retire(StorageDisposition::Delete) => {
                    let identity = require_allocation()?;
                    let client = account.incus(spec)?;
                    if incus_present(capacity, &client, id, immutable_id).await? { client.remove(id, identity).await.map(|receipt| receipt.map(Receipt::Incus)) } else { Ok(None) }
                }
            },
            Capacity::Hostinger(_) => match change {
                Change::Power(running) => {
                    same_id()?;
                    let server = id.parse().map_err(sdk(Provider::Hostinger, "decode the VPS ID"))?;
                    let power = if running { hostinger::Power::Start } else { hostinger::Power::Stop };
                    account.hostinger(capacity)?.power(server, power).await.map(|action| Some(Receipt::Hostinger { server, action }))
                }
                Change::Resize => Err(capacity_error(capacity, id, "a Hostinger upgrade requires a catalog price and billing authorization")),
                Change::PrepareRetirement(_) | Change::Retire(_) => Err(capacity_error(capacity, id, "Hostinger exposes renewal control but does not expose immediate VPS retirement")),
                Change::Adopt => Err(capacity_error(capacity, id, "Hostinger does not expose VPS ownership tags")),
            },
            Capacity::Ssh(_) => Err(capacity_error(capacity, id, "an SSH connection has no provider lifecycle operations")),
        }
    }

    pub async fn change_status(&self, capacity: &Capacity, receipt: &Receipt) -> Result<Completion, VendorsError> {
        let account = self.scope(capacity.credential_scope());
        account.scoped_change_status(capacity, receipt).await
    }

    pub(crate) async fn scoped_change_status(&self, capacity: &Capacity, receipt: &Receipt) -> Result<Completion, VendorsError> {
        match (capacity, receipt) {
            (Capacity::Aws(_), Receipt::Aws(_)) => Ok(Completion::Finished),
            (Capacity::Aws(spec), Receipt::AwsAsset(receipt)) => {
                let client = aws_sdk_ec2::Client::new(&self.aws(&spec.region, capacity).await?);
                aws::assets::applied(&client, receipt).await.map(Completion::from)
            }
            (Capacity::Aws(spec), Receipt::AwsChange(receipt)) => aws::change_ready(spec, receipt, self.aws(&spec.region, capacity).await?).await.map(Completion::from),
            (Capacity::Azure(_), Receipt::Azure(receipt)) => Completion::from_monitor(azure::action_ready(receipt, self.azure(capacity).await?).await),
            (Capacity::Google(spec), Receipt::Google(receipt)) => Completion::from_monitor(google::ready(spec, receipt, self.google(capacity).await?).await),
            (Capacity::Google(spec), Receipt::GoogleResource { operation, region }) => {
                let scope = region.as_deref().map_or(google::OperationScope::Global, google::OperationScope::Region);
                Completion::from_monitor(google::operation_ready(&spec.project, scope, operation, self.google(capacity).await?).await)
            }
            (Capacity::Digitalocean(_), Receipt::Digitalocean(receipt)) => {
                let token = &self.digitalocean(capacity)?;
                match digitalocean::action(*receipt, token).await? {
                    digitalocean::ActionState::Pending => Ok(Completion::Pending),
                    digitalocean::ActionState::Complete => Ok(Completion::Finished),
                    digitalocean::ActionState::Expired => Ok(Completion::Expired),
                    digitalocean::ActionState::Failed => Err(sdk(Provider::Digitalocean, "complete the Droplet action")(format!("action {} failed", receipt.id))),
                }
            }
            (Capacity::Hostinger(_), Receipt::Hostinger { server, action }) => {
                let observed = self.hostinger(capacity)?.action(*server, action.id).await?;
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
                let ownership = owner()?;
                let droplet = id.parse().map_err(sdk(Provider::Digitalocean, "decode the Droplet ID"))?;
                match digitalocean::read(&account.digitalocean(capacity)?, droplet).await? {
                    None => Ok(true),
                    Some(found) => digitalocean::owns(&found, &droplet_tag(ownership)).map(|()| false),
                }
            }
            Capacity::Incus(spec) => {
                let ownership = owner()?;
                let client = account.incus(spec)?;
                if incus_present(capacity, &client, id, immutable_id).await? { client.recover(id, ownership).await.map(|held| held.is_none()) } else { Ok(true) }
            }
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
                digitalocean::adopted(id, &droplet_tag(ownership), &account.digitalocean(capacity)?).await
            }
            Capacity::Incus(spec) => {
                let client = account.incus(spec)?;
                require_incus(capacity, &client, id, immutable_id).await?;
                client.adopted(id, ownership).await
            }
            _ => Err(capacity_error(capacity, id, "this provider or identity cannot establish adoption")),
        }
    }
}

async fn incus_present(capacity: &Capacity, client: &incus::Client, id: &str, immutable_id: &str) -> Result<bool, VendorsError> {
    match client.observe(id).await {
        Err(VendorsError::MissingInstance { provider: Provider::Incus, id: missing }) if missing == id => Ok(false),
        Ok(observed) if observed.id == immutable_id => Ok(true),
        Ok(_) => Err(capacity_error(capacity, id, "the Incus instance identity changed")),
        Err(error) => Err(error),
    }
}

async fn require_incus(capacity: &Capacity, client: &incus::Client, id: &str, immutable_id: &str) -> Result<(), VendorsError> {
    if incus_present(capacity, client, id, immutable_id).await? { Ok(()) } else { Err(VendorsError::MissingInstance { provider: Provider::Incus, id: id.to_owned() }) }
}

fn capacity_error(capacity: &Capacity, id: &str, reason: &str) -> VendorsError { VendorsError::Capacity { target: format!("{capacity} instance {id}"), reason: reason.to_owned() } }
