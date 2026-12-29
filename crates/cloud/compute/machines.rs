use core::{any::Any, fmt, net::IpAddr, num::NonZero};

use bytesize::ByteSize;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Comparison, Difference, Observation, Provider, ProviderError, Refusal, Resource, SyncStatus, http::omit_nulls, is_same};

use crate::disks::DiskKind;
use crate::hardware::Hardware;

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub resizes: bool = true,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Machine {
    pub state: String,
    pub power: PowerState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(flatten)]
    pub hardware: Hardware,
    pub disks: Vec<MachineDisk> = Vec::new(),
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub ephemeral_data: bool = false,
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub temporary_disk: bool = false,
    pub interfaces: Vec<NetworkInterface> = Vec::new(),
    pub public: Vec<IpAddr> = Vec::new(),
    pub private: Vec<IpAddr> = Vec::new(),
    pub removal: Removal = Removal::Stopped,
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
    type Capabilities = Capabilities;

    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(found: &Observation<Self>, change: &Change<'_>, provider: Provider, capabilities: Capabilities) -> Comparison {
        let machine = &found.observed;
        let status = match (change, machine.power) {
            (Change::Retain(_) | Change::Power(Power::Off | Power::Cut), PowerState::Deleting | PowerState::Deleted) => SyncStatus::Synced,
            (_, PowerState::Deleting | PowerState::Deleted) => SyncStatus::Refused(Refusal::State("it is being deleted")),
            (Change::Power(Power::Off | Power::Cut), PowerState::Unknown) if found.failure.is_some() => SyncStatus::Synced,
            (Change::Power(Power::Cut), PowerState::Starting | PowerState::Running | PowerState::Stopping | PowerState::Halted | PowerState::Suspended) => SyncStatus::OutOfSync,
            (_, power) if power.is_settled() && found.is_pending() => SyncStatus::Progressing,
            (Change::Retain(disposition), _) if machine.disks.iter().all(|disk| disk.retention == disposition.for_disk(disk)) => SyncStatus::Synced,
            (Change::Resize(size), _) if size.matches(machine, provider) => SyncStatus::Synced,
            (Change::Resize(Size::Named(_)), _) if machine.size.is_none() => SyncStatus::Refused(Refusal::State("its provider did not report its present size")),
            (Change::Resize(_), _) if !capabilities.resizes => SyncStatus::Refused(Refusal::Unsupported("its provider sells another size as an order of its own")),
            (Change::Power(Power::On), PowerState::Running) | (Change::Power(Power::Off | Power::Cut), PowerState::Stopped) => SyncStatus::Synced,
            (Change::Power(Power::On | Power::Off) | Change::Retain(_), PowerState::Starting | PowerState::Stopping) | (Change::Resize(_), PowerState::Stopping) => SyncStatus::Progressing,
            (Change::Retain(_), _)
            | (Change::Resize(_), PowerState::Stopped)
            | (Change::Power(Power::On), PowerState::Stopped | PowerState::Halted | PowerState::Suspended)
            | (Change::Power(Power::Off), PowerState::Running | PowerState::Halted | PowerState::Suspended) => SyncStatus::OutOfSync,
            (Change::Resize(_), _) => SyncStatus::Refused(Refusal::State("it changes size while stopped")),
            (Change::Power(_), PowerState::Unknown) => SyncStatus::Refused(Refusal::State("its power state is unknown")),
        };
        let difference = match change {
            Change::Power(power) => Difference::new("power", power, machine.power),
            Change::Resize(size) => Difference::new("size", size, &machine.size),
            Change::Retain(disposition) => {
                let (wanted, observed) = machine.disks.iter().map(|disk| (disposition.for_disk(disk), disk.retention)).collect::<(Vec<_>, Vec<_>)>();
                Difference::new("disks", wanted, observed)
            }
        };
        Comparison::of(status, difference)
    }

    fn removal(found: &Observation<Self>) -> SyncStatus {
        match found.observed.power {
            PowerState::Deleted => SyncStatus::Synced,
            PowerState::Deleting | PowerState::Stopping => SyncStatus::Progressing,
            PowerState::Stopped if found.is_pending() => SyncStatus::Progressing,
            PowerState::Stopped => SyncStatus::OutOfSync,
            PowerState::Starting | PowerState::Running | PowerState::Halted | PowerState::Suspended if found.observed.removal != Removal::Stopped => SyncStatus::OutOfSync,
            PowerState::Unknown if found.failure.is_some() => SyncStatus::OutOfSync,
            _ => SyncStatus::Refused(Refusal::State("it must be stopped first")),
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
    Stopping,
    Halted,
    Stopped,
    Suspended,
    Deleting,
    Deleted,
    Unknown,
}

impl PowerState {
    #[must_use]
    pub const fn is_settled(self) -> bool { matches!(self, Self::Running | Self::Halted | Self::Stopped | Self::Suspended) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum AddressScope {
    Public,
    Private,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Removal {
    Stopped,
    Running,
    TermEnd,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MachineDisk {
    pub id: Option<String> = None,
    pub interface: Option<String> = None,
    pub retention: DiskRetention,
    pub boot: bool,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn is_unicast(address: &IpAddr) -> bool {
    let is_link_local = match address {
        IpAddr::V4(address) => address.is_link_local(),
        IpAddr::V6(address) => address.is_unicast_link_local(),
    };
    !(is_link_local || address.is_unspecified() || address.is_loopback() || address.is_multicast())
}
