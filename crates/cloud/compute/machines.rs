use core::{any::Any, fmt, net::IpAddr, num::NonZero};

use bytesize::ByteSize;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Comparison, Condition, Difference, Observation, Provider, ProviderError, Refusal, Resource, SyncStatus};

use crate::hardware::{DiskKind, Hardware};
use crate::logins::LoginKey;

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

pub trait Launch: Any + fmt::Debug + Send + Sync {
    fn is_same(&self, other: &dyn Launch) -> bool;
}

impl<Settings: Any + fmt::Debug + PartialEq + Send + Sync> Launch for Settings {
    fn is_same(&self, other: &dyn Launch) -> bool { (other as &dyn Any).downcast_ref() == Some(self) }
}

// --- [OBSERVATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Machine {
    pub state: String,
    pub power: PowerState,
    pub lifecycle: Lifecycle = Lifecycle::Persistent { local: LocalStorage::None },
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Recovery> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(flatten)]
    pub hardware: Hardware,
    pub disks: Vec<MachineDisk> = Vec::new(),
    pub interfaces: Vec<String> = Vec::new(),
    pub public: Vec<IpAddr> = Vec::new(),
    pub private: Vec<IpAddr> = Vec::new(),
}

impl Machine {
    pub fn address(&self, scope: Option<AddressScope>) -> Option<IpAddr> {
        let first = |addresses: &[IpAddr]| addresses.iter().map(IpAddr::to_canonical).find(is_unicast);
        match scope {
            Some(AddressScope::Public) => first(&self.public),
            Some(AddressScope::Private) => first(&self.private),
            None => first(&self.public).or_else(|| first(&self.private)),
        }
    }
}

impl Resource for Machine {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;

    const KIND: &'static str = "server";

    fn compare(machine: &Observation<Self>, change: &Change<'_>, (): ()) -> Comparison {
        const UNKNOWN: SyncStatus = SyncStatus::Refused(Refusal::State("its power state is unknown"));
        let Self { power, lifecycle, size, disks, .. } = &machine.observed;
        let settled = |is_met: bool| match (machine.is_pending(), is_met) {
            (true, _) => SyncStatus::Progressing,
            (false, true) => SyncStatus::Synced,
            (false, false) => SyncStatus::OutOfSync,
        };
        let status = match (change, power) {
            (Change::Power(Power::On) | Change::Resize(_), PowerState::Deleting | PowerState::Deleted) => SyncStatus::Refused(Refusal::State("it is being deleted")),
            (Change::Power(Power::Off) | Change::Retain(_), PowerState::Deleting | PowerState::Deleted) | (Change::Power(Power::Cut), PowerState::Deleted) => SyncStatus::Synced,
            (Change::Power(Power::On), PowerState::Running)
            | (Change::Power(Power::Off), PowerState::Stopped)
            | (Change::Power(Power::Cut), PowerState::Stopped | PowerState::Suspended | PowerState::Deleting) => settled(true),
            (Change::Power(Power::Off | Power::Cut), _) if *lifecycle == Lifecycle::Ephemeral => SyncStatus::Refused(Refusal::Unsupported("only its deletion ends it")),
            (Change::Power(Power::Cut), _) => SyncStatus::OutOfSync,
            (Change::Power(Power::On | Power::Off), PowerState::Unknown) => UNKNOWN,
            (Change::Power(Power::On | Power::Off), _) => settled(false),
            (Change::Retain(disposition), _) if disposition.changes(&machine.observed).any(|(disk, _)| disk.boot && disk.id.is_none()) =>
                SyncStatus::Refused(Refusal::Unsupported("its boot disk goes with it")),
            (Change::Retain(disposition), _) => settled(disposition.changes(&machine.observed).next().is_none()),
            (Change::Resize(requested), _) => match requested.fits(&machine.observed) {
                Ok(true) => settled(true),
                _ if *power == PowerState::Unknown => UNKNOWN,
                _ if machine.is_pending() => SyncStatus::Progressing,
                Ok(false) if *power == PowerState::Stopped => SyncStatus::OutOfSync,
                Ok(false) => SyncStatus::Refused(Refusal::State("it changes size while stopped")),
                Err(refusal) => SyncStatus::Refused(refusal),
            },
        };
        let difference = match change {
            Change::Power(requested) => Difference::new("power", requested, power),
            Change::Resize(requested) => Difference::new("size", requested, size),
            Change::Retain(disposition) => {
                let (desired, observed) = disks.iter().map(|disk| (disposition.for_disk(disk), disk.retention)).collect::<(Vec<_>, Vec<_>)>();
                Difference::new("disks", desired, observed)
            }
        };
        Comparison::of(status, difference)
    }

    fn removal(machine: &Observation<Self>) -> SyncStatus {
        match (machine.observed.power, machine.observed.lifecycle) {
            (PowerState::Deleted, _) | (_, Lifecycle::Prepaid { renews: Some(false) }) => SyncStatus::Synced,
            (PowerState::Deleting | PowerState::Stopping | PowerState::Stopped | PowerState::ShutDown, _) if machine.is_pending() => SyncStatus::Progressing,
            (PowerState::Deleting | PowerState::Stopping | PowerState::Stopped | PowerState::ShutDown, _) | (_, Lifecycle::Ephemeral | Lifecycle::Prepaid { .. }) => SyncStatus::OutOfSync,
            (PowerState::Unknown, _) if machine.failure().is_some() => SyncStatus::OutOfSync,
            (_, Lifecycle::Persistent { .. }) => SyncStatus::Refused(Refusal::State("it must be stopped first")),
        }
    }
}

impl fmt::Display for Machine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}, {}, {}", self.state, self.size.as_deref().unwrap_or("size unreported"), self.hardware)?;
        [("public", &self.public), ("private", &self.private)]
            .into_iter()
            .filter(|(_, addresses)| !addresses.is_empty())
            .try_for_each(|(kind, addresses)| write!(formatter, ", {kind} {}", addresses.iter().format(", ")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum PowerState {
    Starting,
    Running,
    Paused,
    Stopping,
    #[display("shut down")]
    ShutDown,
    Stopped,
    Suspended,
    Deleting,
    Deleted,
    Unknown,
}

impl From<PowerState> for Condition {
    fn from(power: PowerState) -> Self {
        match power {
            PowerState::Running | PowerState::Paused | PowerState::ShutDown | PowerState::Stopped | PowerState::Suspended => Self::Ready,
            PowerState::Starting | PowerState::Stopping | PowerState::Unknown => Self::Pending,
            PowerState::Deleting | PowerState::Deleted => Self::Leaving,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Lifecycle {
    Persistent { local: LocalStorage },
    Ephemeral,
    Prepaid { renews: Option<bool> },
}

impl Lifecycle {
    pub const fn loses_data_when_stopped(self) -> bool { matches!(self, Self::Ephemeral | Self::Persistent { local: LocalStorage::Data }) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum LocalStorage {
    None,
    Temporary,
    Data,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Recovery {
    #[display("which waits for capacity")]
    Capacity,
    #[display("which left {_0}")]
    FormerHost(String),
    #[display("a member of group {_0}")]
    Group(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum AddressScope {
    Public,
    #[serde(other)]
    Private,
}

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub name: &'input str,
    pub order: &'input MachineOrder,
    pub login: LoginKey<'input>,
    pub port: Option<NonZero<u16>> = None,
}

impl<'input> Request<'input> {
    pub fn launch<Settings: Launch>(&self, provider: Provider) -> Result<&'input Settings, ProviderError> {
        self.order.launch(provider)?.ok_or_else(|| provider.refuse(self.name, "the order does not state what it launches"))
    }

    #[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
    fn require_unprivileged(&self, provider: Provider) -> Result<(), ProviderError> {
        let refusal = Refusal::Unsupported("a new server there takes no login as `root`. Name another user, such as `deploy`");
        (self.login.user != "root").ok_or_else(|| provider.refuse(self.name, refusal))
    }
}

#[derive(Debug)]
pub struct MachineOrder {
    pub size: Size,
    pub boot: BootDisk = BootDisk { .. },
    pub launch: Option<Box<dyn Launch>> = None,
}

impl MachineOrder {
    pub fn launch<Settings: Launch>(&self, provider: Provider) -> Result<Option<&Settings>, ProviderError> {
        let settings = self.launch.as_deref().map(|launch| (launch as &dyn Any).downcast_ref());
        settings.map(|settings| settings.ok_or_else(|| provider.refuse(&self.size, "its launch settings belong to another provider"))).transpose()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Size {
    Named(String),
    Limits { cpus: Option<NonZero<u32>>, memory_bytes: Option<NonZero<u64>> },
}

impl Size {
    pub fn name(&self, provider: Provider) -> Result<&str, ProviderError> {
        match self {
            Self::Named(name) => Ok(name),
            Self::Limits { .. } => Err(provider.refuse(self, Refusal::Unsupported("the provider sells machines by a named size"))),
        }
    }

    pub fn limits(&self, provider: Provider) -> Result<(Option<NonZero<u32>>, Option<NonZero<u64>>), ProviderError> {
        match self {
            Self::Limits { cpus, memory_bytes } => Ok((*cpus, *memory_bytes)),
            Self::Named(name) => Err(provider.refuse(name, Refusal::Unsupported("the provider sizes a machine by its limits"))),
        }
    }

    pub fn fits(&self, machine: &Machine) -> Result<bool, Refusal> {
        let is_met = match self {
            Self::Named(name) => machine.size.as_deref().ok_or(Refusal::State("its provider did not report its present size")).map(|size| size.eq_ignore_ascii_case(name))?,
            Self::Limits { cpus, memory_bytes } =>
                cpus.is_none_or(|limit| machine.hardware.vcpus == Some(limit.get())) && memory_bytes.is_none_or(|limit| machine.hardware.memory_bytes == Some(limit.get())),
        };
        let is_sold_apart = !is_met && matches!(machine.lifecycle, Lifecycle::Prepaid { .. });
        (!is_sold_apart).then_some(is_met).ok_or(Refusal::Unsupported("its provider sells another size as an order of its own"))
    }
}

impl fmt::Display for Size {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(name) => formatter.write_str(name),
            Self::Limits { cpus: None, memory_bytes: None } => formatter.write_str("no limits"),
            Self::Limits { cpus, memory_bytes } => {
                let (cpus, memory) = (cpus.map(|count| format!("{count} vCPUs")), memory_bytes.map(|bytes| format!("{} memory", ByteSize::b(bytes.get()).display().iec())));
                write!(formatter, "{}", cpus.into_iter().chain(memory).format(", "))
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootDisk {
    pub bytes: Option<NonZero<u64>> = None,
    pub kind: Option<DiskKind> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Change<'input> {
    Power(Power),
    Resize(&'input Size),
    Retain(DiskDisposition),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Power {
    On,
    Off,
    Cut,
}

impl Power {
    pub const fn forced(self) -> Option<Self> {
        match self {
            Self::Off => Some(Self::Cut),
            Self::On | Self::Cut => None,
        }
    }
}

// --- [DISKS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MachineDisk {
    pub id: Option<String> = None,
    pub interface: Option<String> = None,
    pub retention: DiskRetention,
    pub boot: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum DiskRetention {
    Retain,
    Delete,
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google", feature = "incus"))]
impl DiskRetention {
    pub(crate) const fn deleted(is_deleted: bool) -> Self { if is_deleted { Self::Delete } else { Self::Retain } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskDisposition {
    pub boot: DiskRetention,
    pub data: DiskRetention = DiskRetention::Retain,
}

impl DiskDisposition {
    pub const fn for_disk(self, disk: &MachineDisk) -> DiskRetention { if disk.boot { self.boot } else { self.data } }

    pub(crate) fn changes(self, machine: &Machine) -> impl Iterator<Item = (&MachineDisk, DiskRetention)> {
        machine.disks.iter().map(move |disk| (disk, self.for_disk(disk))).filter(|(disk, retention)| disk.retention != *retention)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn addresses<'text>(provider: Provider, texts: impl IntoIterator<Item = &'text str>) -> Result<Vec<IpAddr>, ProviderError> {
    let parsed = texts.into_iter().filter(|text| !text.is_empty()).unique().map(str::parse::<IpAddr>).collect::<Result<_, _>>();
    parsed.map_err(ProviderError::sdk(provider, "read an address of the server"))
}

const fn is_unicast(address: &IpAddr) -> bool {
    let is_link_local = match address {
        IpAddr::V4(address) => address.is_link_local(),
        IpAddr::V6(address) => address.is_unicast_link_local(),
    };
    !(is_link_local || address.is_unspecified() || address.is_loopback() || address.is_multicast())
}
