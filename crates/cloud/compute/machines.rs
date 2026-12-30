use core::{any::Any, fmt, net::IpAddr, num::NonZero};

use async_trait::async_trait;
use bytesize::ByteSize;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Comparison, Difference, Observation, Provider, ProviderError, Refusal, Resource, SyncStatus, http::omit_nulls, is_same};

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

// --- [VALUES] --------------------------------------------------------------------------

const DELETION: Refusal = Refusal::State("it is being deleted");
const UNREAD: Refusal = Refusal::State("its power state is unknown");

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
    #[must_use]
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
    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(machine: &Observation<Self>, change: &Change<'_>, provider: Provider, (): ()) -> Comparison {
        let Self { power, size: current, disks, .. } = &machine.observed;
        match change {
            Change::Power(requested) => Comparison::of(requested.status(machine), Difference::new("power", requested, power)),
            Change::Resize(size) => Comparison::of(size.status(machine, provider), Difference::new("size", size, current)),
            Change::Retain(disposition) => {
                let (desired, observed) = disks.iter().map(|disk| (disposition.for_disk(disk), disk.retention)).collect::<(Vec<_>, Vec<_>)>();
                let status = match power {
                    PowerState::Deleting | PowerState::Deleted => SyncStatus::Synced,
                    _ if machine.is_pending() => SyncStatus::Progressing,
                    _ if desired == observed => SyncStatus::Synced,
                    _ => SyncStatus::OutOfSync,
                };
                Comparison::of(status, Difference::new("disks", desired, observed))
            }
        }
    }

    fn removal(machine: &Observation<Self>) -> SyncStatus {
        match (machine.observed.power, machine.observed.lifecycle) {
            (PowerState::Deleted, _) => SyncStatus::Synced,
            (PowerState::Deleting | PowerState::Stopping, _) => SyncStatus::Progressing,
            (PowerState::Stopped | PowerState::ShutDown, _) if machine.is_pending() => SyncStatus::Progressing,
            (PowerState::Unknown, _) if machine.failure.is_some() => SyncStatus::OutOfSync,
            (PowerState::Stopped | PowerState::ShutDown, _) | (PowerState::Starting | PowerState::Running | PowerState::Paused | PowerState::Suspended, Lifecycle::Ephemeral | Lifecycle::Prepaid) =>
                SyncStatus::OutOfSync,
            (PowerState::Starting | PowerState::Running | PowerState::Paused | PowerState::Suspended | PowerState::Unknown, _) => SyncStatus::Refused(Refusal::State("it must be stopped first")),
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

impl PowerState {
    #[must_use]
    pub const fn is_settled(self) -> bool { matches!(self, Self::Running | Self::Paused | Self::ShutDown | Self::Stopped | Self::Suspended) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Lifecycle {
    Persistent { local: LocalStorage },
    Ephemeral,
    Prepaid,
}

impl Lifecycle {
    #[must_use]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum AddressScope {
    Public,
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
    pub(crate) fn resolve_network_reference(&self, provider: Provider, declared: Option<&'input str>, attached: fn(&NetworkAttachment) -> &str) -> Result<Option<&'input str>, ProviderError> {
        let names = |one: &str, other: &str| one.rsplit('/').zip(other.rsplit('/')).all(|(left, right)| is_same(provider, left, right));
        match (declared, self.network.map(attached)) {
            (Some(declared), Some(prepared)) if !names(declared, prepared) => Err(provider.refuse(declared, "the declared network differs from the prepared one")),
            (declared, prepared) => Ok(prepared.or(declared)),
        }
    }

    #[must_use]
    pub fn user_data(&self, user: &str) -> String {
        let settings = omit_nulls(serde_json::json!({
            "disable_root": user != "root",
            "users": [{
                "name": user,
                "groups": [user],
                "primary_group": user,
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
    fn status(&self, machine: &Observation<Machine>, provider: Provider) -> SyncStatus {
        let Machine { power, lifecycle, size, .. } = &machine.observed;
        match power {
            PowerState::Deleting | PowerState::Deleted => SyncStatus::Refused(DELETION),
            _ if machine.is_pending() && *power != PowerState::Unknown => SyncStatus::Progressing,
            _ if self.matches(&machine.observed, provider) => SyncStatus::Synced,
            _ if matches!(self, Self::Named(_)) && size.is_none() => SyncStatus::Refused(Refusal::State("its provider did not report its present size")),
            _ if *lifecycle == Lifecycle::Prepaid => SyncStatus::Refused(Refusal::Unsupported("its provider sells another size as an order of its own")),
            PowerState::Stopped => SyncStatus::OutOfSync,
            PowerState::Unknown => SyncStatus::Refused(UNREAD),
            PowerState::Starting | PowerState::Running | PowerState::Paused | PowerState::Stopping | PowerState::ShutDown | PowerState::Suspended =>
                SyncStatus::Refused(Refusal::State("it changes size while stopped")),
        }
    }

    #[must_use]
    pub fn matches(&self, machine: &Machine, provider: Provider) -> bool {
        match self {
            Self::Named(name) => machine.size.as_deref().is_some_and(|size| is_same(provider, name, size)),
            Self::Limits { cpus, memory_bytes } =>
                cpus.is_none_or(|limit| machine.hardware.vcpus == Some(limit.get())) && memory_bytes.is_none_or(|limit| machine.hardware.memory_bytes == Some(limit.get())),
        }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::IntoStaticStr, strum::VariantNames)]
#[serde(rename_all = "kebab-case")]
pub enum Change<'input> {
    #[strum(serialize = "power")]
    Power(Power),
    #[strum(serialize = "size")]
    Resize(&'input Size),
    #[strum(serialize = "disks")]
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
    const fn is_met_by(self, power: PowerState) -> bool {
        match self {
            Self::On => matches!(power, PowerState::Running),
            Self::Off => matches!(power, PowerState::Stopped),
            Self::Cut => matches!(power, PowerState::Stopped | PowerState::Suspended),
        }
    }

    fn status(self, machine: &Observation<Machine>) -> SyncStatus {
        match (self, machine.observed.power) {
            (Self::On, PowerState::Deleting | PowerState::Deleted) => SyncStatus::Refused(DELETION),
            (Self::Cut, PowerState::Deleting) => SyncStatus::Progressing,
            (Self::Off | Self::Cut, PowerState::Deleting | PowerState::Deleted) => SyncStatus::Synced,
            (_, power) if self.is_met_by(power) && machine.is_pending() => SyncStatus::Progressing,
            (_, power) if self.is_met_by(power) => SyncStatus::Synced,
            (Self::Off | Self::Cut, _) if machine.observed.lifecycle == Lifecycle::Ephemeral => SyncStatus::Refused(Refusal::Unsupported("only its deletion ends it")),
            (Self::On | Self::Off, PowerState::Unknown) => SyncStatus::Refused(UNREAD),
            (Self::On | Self::Off, _) if machine.is_pending() => SyncStatus::Progressing,
            (Self::On | Self::Off | Self::Cut, _) => SyncStatus::OutOfSync,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskDisposition {
    pub boot: DiskRetention,
    pub data: DiskRetention,
}

impl DiskDisposition {
    #[must_use]
    pub const fn for_disk(self, disk: &MachineDisk) -> DiskRetention { if disk.boot { self.boot } else { self.data } }
}

#[async_trait]
pub trait AttachedDisks {
    async fn owned_disks(&self, machine: &Observation<Machine>) -> Result<Vec<Observation<()>>, ProviderError>;

    async fn check_exclusive(&self, machine: &Observation<Machine>, disposition: Option<DiskDisposition>) -> Result<(), ProviderError>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn is_unicast(address: &IpAddr) -> bool {
    let is_link_local = match address {
        IpAddr::V4(address) => address.is_link_local(),
        IpAddr::V6(address) => address.is_unicast_link_local(),
    };
    !(is_link_local || address.is_unspecified() || address.is_loopback() || address.is_multicast())
}
