use core::fmt;
use core::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use crate::hardware::Hardware;
use crate::offers::Offer;
use crate::resource::{Lookup, Observation, Scope, Submission, claimable, is_same, recorded};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "hostinger")]
pub mod hostinger;
#[cfg(feature = "incus")]
pub mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVED]

#[derive(Debug, Serialize)]
pub struct Machine {
    pub id: String,
    pub state: String,
    pub power: PowerState,
    pub region: String,
    pub zone: Option<String>,
    pub size: String,
    #[serde(flatten)]
    pub hardware: Hardware,
    pub public: Vec<IpAddr>,
    pub private: Vec<IpAddr>,
}

impl Machine {
    #[must_use]
    pub const fn is_running(&self) -> bool { matches!(self.power, PowerState::Running) }

    #[must_use]
    pub const fn is_stopped(&self) -> bool { matches!(self.power, PowerState::Stopped) }
}

impl fmt::Display for Machine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({}), {} in {}, {}", self.id, self.state, self.size, self.zone.as_ref().unwrap_or(&self.region), self.hardware)?;
        [("public", &self.public), ("private", &self.private)]
            .into_iter()
            .filter(|(_, addresses)| !addresses.is_empty())
            .try_for_each(|(kind, addresses)| write!(formatter, ", {kind} {}", addresses.iter().format(", ")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum PowerState {
    Starting,
    Running,
    Stopping,
    Halted,
    Stopped,
    Suspended,
    Deleting,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub size: String,
    pub hardware: Hardware,
    pub power: PowerState,
    pub disks: Vec<MachineDisk>,
    pub interfaces: Vec<NetworkInterface>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineDisk {
    pub id: Option<String>,
    pub interface: Option<String>,
    pub retention: DiskRetention,
    pub boot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInterface {
    pub id: String,
    pub primary: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct MachineIdentity<'machine> {
    pub id: &'machine str,
    pub immutable: &'machine str,
    pub owner: Option<Uuid>,
}

impl<'machine> From<&'machine Observation<Instance>> for MachineIdentity<'machine> {
    fn from(machine: &'machine Observation<Instance>) -> Self { Self { id: &machine.identity.id, immutable: &machine.identity.immutable, owner: machine.owner } }
}

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub struct CreateRequest<'request> {
    pub name: &'request str,
    pub owner: Uuid,
    pub network: Option<&'request NetworkAttachment>,
    pub public_key: &'request str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NetworkAttachment {
    pub provider: Provider,
    pub network: String,
    pub subnet: String,
    pub ip_forwarding: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Power(bool),
    Resize,
    DiskRetention(DiskDisposition),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum DiskRetention {
    Retain,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskDisposition {
    pub boot: DiskRetention,
    pub data: DiskRetention,
}

impl DiskDisposition {
    #[must_use]
    pub const fn uniform(retention: DiskRetention) -> Self { Self { boot: retention, data: retention } }

    pub(crate) const fn for_disk(self, disk: &MachineDisk) -> DiskRetention { if disk.boot { self.boot } else { self.data } }

    fn is_settled(self, disks: &[MachineDisk]) -> bool { disks.iter().all(|disk| disk.retention == self.for_disk(disk)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub id: Option<String>,
    pub immutable: Option<String>,
    pub owner: Uuid,
    pub operation: Option<Operation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub awaiting: Option<String>,
}

impl Receipt {
    #[must_use]
    pub fn new(id: impl Into<String>, immutable: Option<String>, owner: Uuid, operation: impl Into<Option<Operation>>) -> Self {
        Self { id: Some(id.into()), immutable, owner, operation: operation.into(), awaiting: None }
    }
}

// --- [PROVIDERS]

#[async_trait(?Send)]
pub trait MachineProvider: fmt::Debug + Send + Sync {
    fn scope(&self) -> &dyn Scope;

    fn matches_size(&self, size: &str, hardware: &Hardware) -> bool;

    async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError>;

    async fn offer(&self, at: Timestamp) -> Result<Offer, ProviderError>;

    async fn create(&self, request: &CreateRequest<'_>) -> Result<Receipt, ProviderError>;

    fn create_is_idempotent(&self) -> bool { false }

    async fn creation_account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn resume(&self, _: &CreateRequest<'_>, held: &Receipt) -> Result<Receipt, ProviderError> { Ok(held.clone()) }

    async fn find_creation(&self, _: Uuid, _: Option<&Receipt>) -> Result<Option<Receipt>, ProviderError> { Ok(None) }

    async fn adopt(&self, machine: &Observation<Instance>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        Err(unsupported(self.scope(), machine, "a machine of this provider carries no owner"))
    }

    async fn set_power(&self, machine: &Observation<Instance>, running: bool, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn resize(&self, machine: &Observation<Instance>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        Err(unsupported(self.scope(), machine, "changing its size is an order at this provider"))
    }

    async fn retain_disks(&self, machine: &Observation<Instance>, _: DiskDisposition, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        Err(unsupported(self.scope(), machine, "the provider fixes the disks' disposition on deletion"))
    }

    async fn delete(&self, machine: &Observation<Instance>, request: Uuid) -> Result<Option<Operation>, ProviderError>;
}

#[derive(Debug, Clone)]
pub struct Machines(Arc<dyn MachineProvider>);

impl<P> From<P> for Machines
where P: MachineProvider + 'static
{
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}

impl Machines {
    #[must_use]
    pub fn provider(&self) -> Provider { self.0.scope().provider() }

    #[must_use]
    pub fn matches_size(&self, machine: &Machine) -> bool { self.0.matches_size(&machine.size, &machine.hardware) }

    pub async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> { self.0.read(id).await }

    pub async fn observe(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Instance>>, ProviderError> { self.0.scope().instance(lookup).await }

    pub async fn offer(&self, at: Timestamp) -> Result<Offer, ProviderError> { self.0.offer(at).await }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.scope().status(operation).await }

    // --- [CREATION]

    pub async fn create(&self, request: &CreateRequest<'_>) -> Result<Receipt, ProviderError> { self.0.create(self.checked(request)?).await }

    #[must_use]
    pub fn create_is_idempotent(&self) -> bool { self.0.create_is_idempotent() }

    pub async fn creation_account(&self) -> Result<Option<String>, ProviderError> { self.0.creation_account().await }

    pub async fn recover(&self, owner: Uuid, held: Option<&Receipt>) -> Result<Option<Receipt>, ProviderError> {
        self.check_receipt(owner, held)?;
        match held {
            Some(Receipt { operation, immutable, awaiting: None, .. }) if operation.is_some() || immutable.is_some() => Ok(held.cloned()),
            _ => match self.observe(Lookup::Owner(owner)).await? {
                Some(Observation { identity, .. }) if held.is_none_or(|held| held.awaiting.is_none()) => Ok(Some(Receipt::new(identity.id, Some(identity.immutable), owner, None))),
                _ => self.0.find_creation(owner, held).await.map(|found| found.or_else(|| held.cloned())),
            },
        }
    }

    pub async fn resume(&self, request: &CreateRequest<'_>, held: &Receipt) -> Result<Receipt, ProviderError> {
        self.check_receipt(request.owner, Some(held))?;
        self.0.resume(self.checked(request)?, held).await
    }

    pub async fn created(&self, receipt: &Receipt) -> Result<Option<Machine>, ProviderError> {
        let status = match &receipt.operation {
            Some(operation) => self.status(operation).await?,
            None => Progress::Finished,
        };
        let Some(id) = receipt.id.as_deref().filter(|_| status != Progress::Pending && receipt.awaiting.is_none()) else { return Ok(None) };
        let refused = |reason| ProviderError::configuration(self.provider(), id, reason);
        match self.observe(Lookup::Id(id)).await? {
            Some(found) if found.owner.is_some_and(|owner| owner != receipt.owner) => Err(refused("it has another owner")),
            Some(found) if receipt.immutable.as_deref().is_some_and(|immutable| !is_same(self.provider(), immutable, &found.identity.immutable)) =>
                Err(refused("it no longer has its recorded identity")),
            Some(found) if found.ready && found.owner.is_some() => self
                .read(id)
                .await?
                .map(|machine| is_same(self.provider(), &machine.id, &found.identity.immutable).then_some(machine).ok_or_else(|| refused("the machine changed while reading its connection details")))
                .transpose(),
            _ => Ok(None),
        }
    }

    fn check_receipt(&self, owner: Uuid, held: Option<&Receipt>) -> Result<(), ProviderError> {
        held.is_none_or(|receipt| receipt.owner == owner).ok_or_else(|| ProviderError::configuration(self.provider(), owner, "the creation receipt belongs to another owner"))
    }

    fn checked<'request>(&self, request: &'request CreateRequest<'request>) -> Result<&'request CreateRequest<'request>, ProviderError> {
        let is_foreign = request.network.is_some_and(|network| network.provider != self.provider());
        (!is_foreign).then_some(request).ok_or_else(|| ProviderError::configuration(self.provider(), request.name, "the network attachment belongs to another provider"))
    }

    // --- [CHANGES]

    pub async fn adopt(&self, machine: MachineIdentity<'_>) -> Result<Submission, ProviderError> {
        let owner = self.owner(machine)?;
        let operation = match claimable(self.provider(), self.observe(Lookup::Id(machine.id)).await?, (machine.id, machine.immutable), owner)? {
            Some(found) => self.0.adopt(&found, owner).await?,
            None => None,
        };
        Ok(Submission::new(machine.id, operation))
    }

    pub async fn is_adopted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        let owner = self.owner(machine)?;
        claimable(self.provider(), self.observe(Lookup::Id(machine.id)).await?, (machine.id, machine.immutable), owner).map(|unclaimed| unclaimed.is_none())
    }

    pub async fn update(&self, machine: MachineIdentity<'_>, change: Change, request: Uuid) -> Result<Submission, ProviderError> {
        let found = self.owned(machine).await?;
        let refused = |reason| ProviderError::configuration(self.provider(), machine.id, reason);
        let operation = match (change, found) {
            (Change::DiskRetention(_), None) => None,
            (_, None) => return Err(refused("it does not exist")),
            (Change::DiskRetention(_), Some(found)) if found.observed.power == PowerState::Deleting => None,
            (Change::DiskRetention(retention), Some(found)) => {
                self.check_disks(&found, machine, retention).await?;
                if retention.is_settled(&found.observed.disks) { None } else { self.0.retain_disks(&found, retention, request).await? }
            }
            (Change::Resize, Some(found)) if self.0.matches_size(&found.observed.size, &found.observed.hardware) => None,
            (Change::Resize, Some(found)) if found.observed.power == PowerState::Stopped => self.0.resize(&found, request).await?,
            (Change::Resize, Some(_)) => return Err(refused("it changes size while stopped")),
            (Change::Power(running), Some(found)) => match (found.observed.power, running) {
                (PowerState::Running | PowerState::Starting, true) | (PowerState::Stopped | PowerState::Stopping, false) => None,
                (PowerState::Stopped | PowerState::Halted, true) | (PowerState::Running | PowerState::Halted, false) => self.0.set_power(&found, running, request).await?,
                _ => return Err(refused("it is suspended, being deleted or in an unknown state")),
            },
        };
        Ok(Submission::new(machine.id, operation))
    }

    pub async fn delete(&self, machine: MachineIdentity<'_>, retention: DiskDisposition, request: Uuid) -> Result<Submission, ProviderError> {
        let operation = match self.owned(machine).await? {
            None => None,
            Some(found) if found.observed.power == PowerState::Deleting => None,
            Some(found) => {
                self.check_disks(&found, machine, retention).await?;
                (found.observed.power == PowerState::Stopped && retention.is_settled(&found.observed.disks))
                    .ok_or_else(|| ProviderError::configuration(self.provider(), machine.id, "it must be stopped, with every disk kept or deleted as requested"))?;
                self.0.delete(&found, request).await?
            }
        };
        Ok(Submission::new(machine.id, operation))
    }

    pub async fn is_deleted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> { self.owned(machine).await.map(|found| found.is_none()) }

    fn owner(&self, machine: MachineIdentity<'_>) -> Result<Uuid, ProviderError> {
        machine.owner.ok_or_else(|| ProviderError::configuration(self.provider(), machine.id, "changing a machine requires its recorded owner"))
    }

    async fn owned(&self, machine: MachineIdentity<'_>) -> Result<Option<Observation<Instance>>, ProviderError> {
        self.owner(machine)?;
        self.observe(Lookup::Id(machine.id)).await?.map(|found| recorded(self.provider(), Some(found), (machine.id, machine.immutable), machine.owner)).transpose()
    }

    async fn check_disks(&self, found: &Observation<Instance>, machine: MachineIdentity<'_>, retention: DiskDisposition) -> Result<(), ProviderError> {
        let deleted = found.observed.disks.iter().filter(|disk| retention.for_disk(disk) == DiskRetention::Delete).filter_map(|disk| Some((disk.id.as_deref()?, disk.boot)));
        join_all(deleted.map(async |(id, boot)| {
            let disk = self.0.scope().disk(Lookup::Id(id)).await?;
            let is_exclusive =
                disk.is_some_and(|disk| (disk.owner == machine.owner || boot && disk.owner.is_none()) && disk.observed.attached.iter().all(|held| is_same(self.provider(), &held.machine, machine.id)));
            is_exclusive.ok_or_else(|| ProviderError::configuration(self.provider(), id, "deleting it with the machine would delete a disk of another owner or machine"))
        }))
        .await
        .into_iter()
        .collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unsupported(scope: &dyn Scope, machine: &Observation<Instance>, reason: &'static str) -> ProviderError { ProviderError::configuration(scope.provider(), &machine.identity.id, reason) }
