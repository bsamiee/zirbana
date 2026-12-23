use core::fmt;
use core::net::IpAddr;
use std::borrow::Cow;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Progress, Provider, ProviderError};

use crate::hardware::Hardware;
use crate::resource::{Operation, Submitted, is_same, providers};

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
    pub const fn is_stopped(&self) -> bool { matches!(self.power, PowerState::Stopped | PowerState::Deallocated) }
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
    Running,
    Stopped,
    Deallocated,
    Suspended,
    Transitioning,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct MachineIdentity<'machine> {
    pub id: &'machine str,
    pub immutable: &'machine str,
    pub owner: Option<Uuid>,
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "incus"))]
impl MachineIdentity<'_> {
    pub(crate) fn owner(&self, provider: Provider) -> Result<Uuid, ProviderError> {
        self.owner.ok_or_else(|| ProviderError::configuration(provider, self.id, "changing a machine requires its recorded owner"))
    }
}

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub struct CreateRequest<'request> {
    pub name: &'request str,
    pub owner: Uuid,
    pub launch: &'request Launch,
    pub network: Option<&'request NetworkAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NetworkAttachment {
    pub provider: Provider,
    pub network: String,
    pub subnet: String,
    pub ip_forwarding: bool,
}

providers! {
    #[derive(Debug, Clone)]
    Launch {
        "aws" Aws(aws::Launch),
        "azure" Azure(azure::Launch),
        "digitalocean" Digitalocean(digitalocean::Launch),
        "google" Google(google::Launch),
        "hostinger" Hostinger(hostinger::Launch),
        "incus" Incus(incus::Launch),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Power(bool),
    Resize,
    DiskRetention(DiskRetention),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiskRetention {
    Retain,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Creation {
    Instance(Receipt),
    #[cfg(feature = "hostinger")]
    Hostinger(hostinger::Creation),
}

impl Creation {
    #[cfg_attr(not(feature = "hostinger"), expect(clippy::unnecessary_wraps, reason = "a Hostinger order has no machine until it is paid"))]
    #[must_use]
    pub fn id(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Instance(held) => Some(Cow::Borrowed(&held.id)),
            #[cfg(feature = "hostinger")]
            Self::Hostinger(held) => held.machine.map(|id| Cow::Owned(id.to_string())),
        }
    }

    #[must_use]
    pub fn immutable_id(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Instance(held) => held.immutable.as_deref().map(Cow::Borrowed),
            #[cfg(feature = "hostinger")]
            Self::Hostinger(_) => self.id(),
        }
    }
}

impl From<Receipt> for Creation {
    fn from(held: Receipt) -> Self { Self::Instance(held) }
}

impl<'held> TryFrom<&'held Creation> for &'held Receipt {
    type Error = ProviderError;

    fn try_from(creation: &'held Creation) -> Result<Self, Self::Error> {
        match creation {
            Creation::Instance(held) => Ok(held),
            #[cfg(feature = "hostinger")]
            Creation::Hostinger(_) => Err(ProviderError::configuration(Provider::Hostinger, "the recorded creation", "it is a Hostinger order")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub id: String,
    pub owner: Uuid,
    pub immutable: Option<String>,
    pub operation: Option<Operation>,
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "incus"))]
impl Receipt {
    pub(crate) fn recovered(held: Option<&Self>, found: Option<Self>) -> Option<Self> {
        match (held.cloned(), found) {
            (Some(held), Some(found)) => Some(Self { operation: held.operation.or(found.operation), ..found }),
            (held, found) => found.or(held),
        }
    }
}

// --- [PROVIDERS]

providers! {
    #[derive(Debug, Clone)]
    Machines as machines {
        "aws" Aws(Box<aws::Machines>),
        "azure" Azure(azure::Machines),
        "digitalocean" Digitalocean(digitalocean::Machines),
        "google" Google(google::Machines),
        "hostinger" Hostinger(hostinger::Machines),
        "incus" Incus(incus::Machines),
    }
}

impl Machines {
    #[must_use]
    pub fn matches_size(&self, machine: &Machine) -> bool { machines!(self, machines => machines.matches_size(machine)) }

    #[must_use]
    pub const fn can_resize(&self, machine: &Machine) -> bool {
        match self.provider() {
            Provider::Azure => matches!(machine.power, PowerState::Deallocated),
            Provider::Hostinger => false,
            _ => machine.is_stopped(),
        }
    }

    pub async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> { machines!(self, machines => machines.read(id).await) }

    pub async fn create(&self, request: &CreateRequest<'_>, public_key: &str) -> Result<Creation, ProviderError> {
        self.check(request)?;
        machines!(self, machines => machines.create(request.launch.try_into()?, request, public_key).await.map(Creation::from))
    }

    pub async fn recover(&self, request: &CreateRequest<'_>, held: Option<&Creation>) -> Result<Option<Creation>, ProviderError> {
        self.check(request)?;
        if let Some(Creation::Instance(Receipt { immutable: Some(_), .. })) = held {
            return Ok(held.cloned());
        }
        machines!(self, machines => machines.recover(request.launch.try_into()?, request, held.map(TryInto::try_into).transpose()?).await.map(|found| found.map(Creation::from)))
    }

    pub async fn created(&self, creation: &Creation) -> Result<Option<Machine>, ProviderError> {
        let ready = machines!(self, machines => machines.is_created(creation.try_into()?).await)?;
        let found = match creation.id().filter(|_| ready) {
            Some(id) => self.read(&id).await?,
            None => None,
        };
        match (found, creation.immutable_id()) {
            (Some(machine), Some(immutable)) if !is_same(self.provider(), &immutable, &machine.id) =>
                Err(ProviderError::configuration(self.provider(), immutable, "the machine's immutable ID differs from its creation")),
            (found, _) => Ok(found),
        }
    }

    pub async fn adopt(&self, machine: MachineIdentity<'_>, request: Uuid) -> Result<Submitted, ProviderError> { machines!(self, machines => machines.adopt(machine, request).await) }

    pub async fn is_adopted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> { machines!(self, machines => machines.is_adopted(machine).await) }

    pub async fn update(&self, machine: MachineIdentity<'_>, change: Change, request: Uuid) -> Result<Submitted, ProviderError> {
        machines!(self, machines => machines.update(machine, change, request).await)
    }

    pub async fn delete(&self, machine: MachineIdentity<'_>, disks: DiskRetention, request: Uuid) -> Result<Submitted, ProviderError> {
        machines!(self, machines => machines.delete(machine, disks, request).await)
    }

    pub async fn is_deleted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> { machines!(self, machines => machines.is_deleted(machine).await) }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { machines!(self, machines => machines.status(operation.try_into()?).await) }

    fn check(&self, request: &CreateRequest<'_>) -> Result<(), ProviderError> {
        request
            .network
            .is_none_or(|network| network.provider == self.provider())
            .ok_or_else(|| ProviderError::configuration(self.provider(), request.name, "the network attachment belongs to another provider"))
    }
}
