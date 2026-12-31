use core::{any::Any, fmt, net::IpAddr, num::NonZero};

use bytesize::ByteSize;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Comparison, Condition, Difference, Observation, Provider, ProviderError, Refusal, Resource, SyncStatus, http::omit_nulls};

use crate::hardware::{DiskKind, Hardware};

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
    pub interfaces: Vec<NetworkInterface> = Vec::new(),
    pub public: Vec<IpAddr> = Vec::new(),
    pub private: Vec<IpAddr> = Vec::new(),
}

impl Machine {
    pub fn address(&self, scope: Option<AddressScope>) -> Option<IpAddr> {
        let first = |addresses: &[IpAddr]| addresses.iter().map(IpAddr::to_canonical).filter(is_unicast).min();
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
    const MANAGED: &'static [&'static str] = &["power", "size", "disks"];

    fn compare(machine: &Observation<Self>, change: &Change<'_>, (): ()) -> Comparison {
        let Self { power, lifecycle, size, disks, .. } = &machine.observed;
        let is_leaving = matches!(power, PowerState::Deleting | PowerState::Deleted);
        let (difference, fit) = match change {
            Change::Power(requested) => (Difference::new("power", requested, power), Ok(requested.is_met(*power))),
            Change::Resize(requested) => (Difference::new("size", requested, size), requested.fits(&machine.observed)),
            Change::Retain(disposition) => {
                let (desired, observed) = disks.iter().map(|disk| (disposition.for_disk(disk), disk.retention)).collect::<(Vec<_>, Vec<_>)>();
                (Difference::new("disks", &desired, &observed), Ok(is_leaving || desired == observed))
            }
        };
        let is_met = fit == Ok(true);
        let refusal = match change {
            Change::Power(Power::On) | Change::Resize(_) if is_leaving => Some(Refusal::State("it is being deleted")),
            _ if is_met => None,
            Change::Power(Power::Off | Power::Cut) if *lifecycle == Lifecycle::Ephemeral => Some(Refusal::Unsupported("only its deletion ends it")),
            Change::Power(Power::On | Power::Off) | Change::Resize(_) if *power == PowerState::Unknown => Some(Refusal::State("its power state is unknown")),
            Change::Resize(_) if !machine.is_pending() => fit.err().or((*power != PowerState::Stopped).then_some(Refusal::State("it changes size while stopped"))),
            Change::Power(_) | Change::Resize(_) | Change::Retain(_) => None,
        };
        let is_awaited = match change {
            Change::Power(Power::On) | Change::Resize(_) => *power != PowerState::Unknown,
            Change::Power(Power::Off) | Change::Retain(_) => !is_leaving,
            Change::Power(Power::Cut) => is_met && *power != PowerState::Deleted,
        };
        Comparison { refusal, is_changing: is_awaited && machine.is_pending(), differences: Vec::from_iter((!is_met).then_some(difference)) }
    }

    fn removal(machine: &Observation<Self>) -> SyncStatus {
        match machine.observed.power {
            PowerState::Deleted => SyncStatus::Synced,
            PowerState::Deleting | PowerState::Stopping | PowerState::Stopped | PowerState::ShutDown if machine.is_pending() => SyncStatus::Progressing,
            PowerState::Deleting | PowerState::Stopping | PowerState::Stopped | PowerState::ShutDown => SyncStatus::OutOfSync,
            PowerState::Unknown if machine.failure().is_some() => SyncStatus::OutOfSync,
            PowerState::Starting | PowerState::Running | PowerState::Paused | PowerState::Suspended | PowerState::Unknown => match machine.observed.lifecycle {
                Lifecycle::Ephemeral | Lifecycle::Prepaid => SyncStatus::OutOfSync,
                Lifecycle::Persistent { .. } => SyncStatus::Refused(Refusal::State("it must be stopped first")),
            },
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
    Prepaid,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct NetworkInterface {
    pub id: String,
    pub primary: bool,
}

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub name: &'input str,
    pub size: &'input Size,
    pub boot: BootDisk<'input>,
    pub network: Option<&'input NetworkAttachment>,
    pub user: &'input str,
    pub public_key: &'input str,
    pub port: Option<NonZero<u16>>,
    pub launch: &'input dyn Launch,
}

impl<'input> Request<'input> {
    pub fn launch<Settings: Launch>(&self, provider: Provider) -> Result<&'input Settings, ProviderError> {
        self.network.is_none_or(|network| network.provider == provider).ok_or_else(|| provider.refuse(self.name, "the network attachment belongs to another provider"))?;
        (self.launch as &dyn Any).downcast_ref().ok_or_else(|| provider.refuse(self.name, "its launch settings belong to another provider"))
    }

    #[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "incus"))]
    pub(crate) fn networks(&self, provider: Provider, network: Option<&'input str>, subnet: Option<&'input str>) -> Result<(Option<&'input str>, Option<&'input str>), ProviderError> {
        let names = |one: &str, other: &str| one.rsplit('/').zip(other.rsplit('/')).all(|(left, right)| left.eq_ignore_ascii_case(right));
        let resolved = |declared: Option<&'input str>, prepared: Option<&'input String>| match (declared, prepared) {
            (Some(declared), Some(prepared)) if !names(declared, prepared) => Err(provider.refuse(declared, "the declared network differs from the prepared one")),
            (declared, prepared) => Ok(prepared.map(String::as_str).or(declared)),
        };
        Ok((resolved(network, self.network.map(|prepared| &prepared.network))?, resolved(subnet, self.network.map(|prepared| &prepared.subnet))?))
    }

    pub fn user_data(&self) -> String {
        let settings = omit_nulls(serde_json::json!({
            "disable_root": self.user != "root",
            "users": [{
                "name": self.user,
                "groups": [self.user],
                "primary_group": self.user,
                "lock_passwd": true,
                "sudo": "ALL=(ALL) NOPASSWD:ALL",
                "ssh_authorized_keys": [self.public_key]
            }],
            "runcmd": self.ssh_port_script().map(|script| [script]),
        }));
        format!("#cloud-config\n{settings}\n")
    }

    pub(crate) fn ssh_port_script(&self) -> Option<String> {
        let port = self.port?;
        Some(format!(
            r"echo '(allow sshd_t port_type (tcp_socket (name_bind)))' > /run/sshd-port.cil
semodule -i /run/sshd-port.cil
firewall-cmd --permanent --service=ssh --add-port={port}/tcp
firewall-cmd --reload
test -e /etc/ssh/sshd_config || cp /usr/etc/ssh/sshd_config /etc/ssh/
sed -i '/^\s*port\b/Id' /etc/ssh/sshd_config /etc/ssh/sshd_config.d/*.conf
sed -i '1i Port {port}' /etc/ssh/sshd_config
systemctl daemon-reload
systemctl try-restart 'ssh.s*' 'sshd.s*'"
        ))
    }
}

pub trait Launch: Any + fmt::Debug + Send + Sync {
    fn is_same(&self, other: &dyn Launch) -> bool;
}

impl<Settings: Any + fmt::Debug + PartialEq + Send + Sync> Launch for Settings {
    fn is_same(&self, other: &dyn Launch) -> bool { (other as &dyn Any).downcast_ref() == Some(self) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Size {
    Named(String),
    Limits { cpus: Option<NonZero<u32>>, memory_bytes: Option<NonZero<u64>> },
}

impl Size {
    pub fn fits(&self, machine: &Machine) -> Result<bool, Refusal> {
        let is_met = match self {
            Self::Named(name) => machine.size.as_deref().ok_or(Refusal::State("its provider did not report its present size")).map(|size| size.eq_ignore_ascii_case(name))?,
            Self::Limits { cpus, memory_bytes } =>
                cpus.is_none_or(|limit| machine.hardware.vcpus == Some(limit.get())) && memory_bytes.is_none_or(|limit| machine.hardware.memory_bytes == Some(limit.get())),
        };
        let is_sold_apart = !is_met && machine.lifecycle == Lifecycle::Prepaid;
        (!is_sold_apart).then_some(is_met).ok_or(Refusal::Unsupported("its provider sells another size as an order of its own"))
    }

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BootDisk<'input> {
    pub bytes: Option<NonZero<u64>>,
    pub kind: Option<&'input DiskKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NetworkAttachment {
    pub provider: Provider,
    pub network: String,
    pub subnet: String,
    pub ip_forwarding: bool,
    pub ipv6: Option<AddressScope> = None,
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

    const fn is_met(self, state: PowerState) -> bool {
        match self {
            Self::On => matches!(state, PowerState::Running),
            Self::Off => matches!(state, PowerState::Stopped | PowerState::Deleting | PowerState::Deleted),
            Self::Cut => matches!(state, PowerState::Stopped | PowerState::Suspended | PowerState::Deleting | PowerState::Deleted),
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
    pub data: DiskRetention,
}

impl DiskDisposition {
    pub const fn for_disk(self, disk: &MachineDisk) -> DiskRetention { if disk.boot { self.boot } else { self.data } }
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
