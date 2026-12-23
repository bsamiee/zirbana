use core::fmt;
use core::net::IpAddr;
use std::borrow::Cow;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Progress, Provider, ProviderError};

use crate::hardware::Hardware;
use crate::resource::{Operation, Submitted, is_same, variants};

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

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Launch {
    #[cfg(feature = "aws")]
    Aws(aws::Launch),
    #[cfg(feature = "azure")]
    Azure(azure::Launch),
    #[cfg(feature = "digitalocean")]
    Digitalocean(digitalocean::Launch),
    #[cfg(feature = "google")]
    Google(google::Launch),
    #[cfg(feature = "hostinger")]
    Hostinger(hostinger::Launch),
    #[cfg(feature = "incus")]
    Incus(incus::Launch),
}

impl Launch {
    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => Provider::Aws,
            #[cfg(feature = "azure")]
            Self::Azure(_) => Provider::Azure,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Provider::Digitalocean,
            #[cfg(feature = "google")]
            Self::Google(_) => Provider::Google,
            #[cfg(feature = "hostinger")]
            Self::Hostinger(_) => Provider::Hostinger,
            #[cfg(feature = "incus")]
            Self::Incus(_) => Provider::Incus,
        }
    }
}

variants!(Launch:
    "aws" Aws(aws::Launch) beside ["azure" "digitalocean" "google" "hostinger" "incus"],
    "azure" Azure(azure::Launch) beside ["aws" "digitalocean" "google" "hostinger" "incus"],
    "digitalocean" Digitalocean(digitalocean::Launch) beside ["aws" "azure" "google" "hostinger" "incus"],
    "google" Google(google::Launch) beside ["aws" "azure" "digitalocean" "hostinger" "incus"],
    "hostinger" Hostinger(hostinger::Launch) beside ["aws" "azure" "digitalocean" "google" "incus"],
    "incus" Incus(incus::Launch) beside ["aws" "azure" "digitalocean" "google" "hostinger"],
);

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
#[serde(tag = "provider", content = "machine", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Creation {
    #[cfg(feature = "aws")]
    Aws(aws::Creation),
    #[cfg(feature = "azure")]
    Azure(azure::Creation),
    #[cfg(feature = "digitalocean")]
    Digitalocean(digitalocean::Creation),
    #[cfg(feature = "google")]
    Google(google::Creation),
    #[cfg(feature = "hostinger")]
    Hostinger(hostinger::Creation),
    #[cfg(feature = "incus")]
    Incus(incus::Creation),
}

impl Creation {
    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => Provider::Aws,
            #[cfg(feature = "azure")]
            Self::Azure(_) => Provider::Azure,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Provider::Digitalocean,
            #[cfg(feature = "google")]
            Self::Google(_) => Provider::Google,
            #[cfg(feature = "hostinger")]
            Self::Hostinger(_) => Provider::Hostinger,
            #[cfg(feature = "incus")]
            Self::Incus(_) => Provider::Incus,
        }
    }

    #[cfg_attr(not(feature = "hostinger"), expect(clippy::unnecessary_wraps, reason = "a Hostinger order has no machine until it is paid"))]
    #[must_use]
    pub fn id(&self) -> Option<Cow<'_, str>> {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(held) => Some(Cow::Borrowed(&held.id)),
            #[cfg(feature = "azure")]
            Self::Azure(held) => Some(Cow::Borrowed(&held.id)),
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(held) => Some(Cow::Borrowed(&held.id)),
            #[cfg(feature = "google")]
            Self::Google(held) => Some(Cow::Borrowed(&held.name)),
            #[cfg(feature = "hostinger")]
            Self::Hostinger(held) => held.machine.map(|id| Cow::Owned(id.to_string())),
            #[cfg(feature = "incus")]
            Self::Incus(held) => Some(Cow::Borrowed(&held.name)),
        }
    }

    #[must_use]
    pub fn immutable_id(&self) -> Option<Cow<'_, str>> {
        match self {
            #[cfg(feature = "azure")]
            Self::Azure(held) => held.immutable.as_deref().map(Cow::Borrowed),
            #[cfg(feature = "google")]
            Self::Google(held) => held.immutable.map(|id| Cow::Owned(id.to_string())),
            #[cfg(feature = "incus")]
            Self::Incus(held) => held.immutable.as_deref().map(Cow::Borrowed),
            #[cfg(any(feature = "aws", feature = "digitalocean", feature = "hostinger"))]
            _ => self.id(),
        }
    }
}

variants!(Creation:
    "aws" Aws(aws::Creation) beside ["azure" "digitalocean" "google" "hostinger" "incus"],
    "azure" Azure(azure::Creation) beside ["aws" "digitalocean" "google" "hostinger" "incus"],
    "digitalocean" Digitalocean(digitalocean::Creation) beside ["aws" "azure" "google" "hostinger" "incus"],
    "google" Google(google::Creation) beside ["aws" "azure" "digitalocean" "hostinger" "incus"],
    "hostinger" Hostinger(hostinger::Creation) beside ["aws" "azure" "digitalocean" "google" "incus"],
    "incus" Incus(incus::Creation) beside ["aws" "azure" "digitalocean" "google" "hostinger"],
);

// --- [PROVIDERS]

macro_rules! dispatch {
    ($machines:expr, $provider:ident => $operation:expr) => {
        match $machines {
            #[cfg(feature = "aws")]
            Machines::Aws($provider) => $operation,
            #[cfg(feature = "azure")]
            Machines::Azure($provider) => $operation,
            #[cfg(feature = "digitalocean")]
            Machines::Digitalocean($provider) => $operation,
            #[cfg(feature = "google")]
            Machines::Google($provider) => $operation,
            #[cfg(feature = "hostinger")]
            Machines::Hostinger($provider) => $operation,
            #[cfg(feature = "incus")]
            Machines::Incus($provider) => $operation,
        }
    };
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Machines {
    #[cfg(feature = "aws")]
    Aws(Box<aws::Machines>),
    #[cfg(feature = "azure")]
    Azure(azure::Machines),
    #[cfg(feature = "digitalocean")]
    Digitalocean(digitalocean::Machines),
    #[cfg(feature = "google")]
    Google(google::Machines),
    #[cfg(feature = "hostinger")]
    Hostinger(hostinger::Machines),
    #[cfg(feature = "incus")]
    Incus(incus::Machines),
}

impl Machines {
    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => Provider::Aws,
            #[cfg(feature = "azure")]
            Self::Azure(_) => Provider::Azure,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Provider::Digitalocean,
            #[cfg(feature = "google")]
            Self::Google(_) => Provider::Google,
            #[cfg(feature = "hostinger")]
            Self::Hostinger(_) => Provider::Hostinger,
            #[cfg(feature = "incus")]
            Self::Incus(_) => Provider::Incus,
        }
    }

    #[must_use]
    pub fn matches_size(&self, machine: &Machine) -> bool { dispatch!(self, machines => machines.matches_size(machine)) }

    #[must_use]
    pub const fn can_resize(&self, machine: &Machine) -> bool {
        match self.provider() {
            Provider::Azure => matches!(machine.power, PowerState::Deallocated),
            Provider::Hostinger => false,
            _ => machine.is_stopped(),
        }
    }

    pub async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> { dispatch!(self, machines => machines.read(id).await) }

    pub async fn create(&self, request: &CreateRequest<'_>, public_key: &str) -> Result<Creation, ProviderError> {
        self.check(request)?;
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(machines) => machines.create(request.launch.try_into()?, request, public_key).await.map(Creation::Aws),
            #[cfg(feature = "azure")]
            Self::Azure(machines) => machines.create(request.launch.try_into()?, request, public_key).await.map(Creation::Azure),
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(machines) => machines.create(request.launch.try_into()?, request, public_key).await.map(Creation::Digitalocean),
            #[cfg(feature = "google")]
            Self::Google(machines) => machines.create(request.launch.try_into()?, request, public_key).await.map(Creation::Google),
            #[cfg(feature = "hostinger")]
            Self::Hostinger(machines) => machines.create(request.launch.try_into()?, request, public_key).await.map(Creation::Hostinger),
            #[cfg(feature = "incus")]
            Self::Incus(machines) => machines.create(request.launch.try_into()?, request, public_key).await.map(Creation::Incus),
        }
    }

    pub async fn recover(&self, request: &CreateRequest<'_>, held: Option<&Creation>) -> Result<Option<Creation>, ProviderError> {
        self.check(request)?;
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(machines) => machines.recover(request.launch.try_into()?, request, held.map(TryInto::try_into).transpose()?).await.map(|found| found.map(Creation::Aws)),
            #[cfg(feature = "azure")]
            Self::Azure(machines) => machines.recover(request.launch.try_into()?, request, held.map(TryInto::try_into).transpose()?).await.map(|found| found.map(Creation::Azure)),
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(machines) => machines.recover(request.launch.try_into()?, request, held.map(TryInto::try_into).transpose()?).await.map(|found| found.map(Creation::Digitalocean)),
            #[cfg(feature = "google")]
            Self::Google(machines) => machines.recover(request.launch.try_into()?, request, held.map(TryInto::try_into).transpose()?).await.map(|found| found.map(Creation::Google)),
            #[cfg(feature = "hostinger")]
            Self::Hostinger(machines) => machines.recover(request.launch.try_into()?, request, held.map(TryInto::try_into).transpose()?).await.map(|found| found.map(Creation::Hostinger)),
            #[cfg(feature = "incus")]
            Self::Incus(machines) => machines.recover(request.launch.try_into()?, request, held.map(TryInto::try_into).transpose()?).await.map(|found| found.map(Creation::Incus)),
        }
    }

    pub async fn created(&self, creation: &Creation) -> Result<Option<Machine>, ProviderError> {
        let ready = match self {
            #[cfg(feature = "aws")]
            Self::Aws(machines) => machines.is_created(creation.try_into()?).await,
            #[cfg(feature = "azure")]
            Self::Azure(machines) => machines.is_created(creation.try_into()?).await,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(machines) => machines.is_created(creation.try_into()?).await,
            #[cfg(feature = "google")]
            Self::Google(machines) => machines.is_created(creation.try_into()?).await,
            #[cfg(feature = "hostinger")]
            Self::Hostinger(machines) => machines.is_created(creation.try_into()?).await,
            #[cfg(feature = "incus")]
            Self::Incus(machines) => machines.is_created(creation.try_into()?).await,
        }?;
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

    pub async fn adopt(&self, machine: MachineIdentity<'_>, request: Uuid) -> Result<Submitted, ProviderError> { dispatch!(self, machines => machines.adopt(machine, request).await) }

    pub async fn is_adopted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> { dispatch!(self, machines => machines.is_adopted(machine).await) }

    pub async fn update(&self, machine: MachineIdentity<'_>, change: Change, request: Uuid) -> Result<Submitted, ProviderError> {
        dispatch!(self, machines => machines.update(machine, change, request).await)
    }

    pub async fn delete(&self, machine: MachineIdentity<'_>, disks: DiskRetention, request: Uuid) -> Result<Submitted, ProviderError> {
        dispatch!(self, machines => machines.delete(machine, disks, request).await)
    }

    pub async fn is_deleted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> { dispatch!(self, machines => machines.is_deleted(machine).await) }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { dispatch!(self, machines => machines.status(operation.try_into()?).await) }

    fn check(&self, request: &CreateRequest<'_>) -> Result<(), ProviderError> {
        request
            .network
            .is_none_or(|network| network.provider == self.provider())
            .ok_or_else(|| ProviderError::configuration(self.provider(), request.name, "the network attachment belongs to another provider"))
    }
}
