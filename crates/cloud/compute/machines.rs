use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;

use bytesize::ByteSize;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "aws", feature = "digitalocean", feature = "incus"))]
use zirbana_accounts::http::stated;
use zirbana_accounts::{Observation, Provider, ProviderError, Refusal, Resource, Standing, is_same};

use crate::disks::{DiskKind, is_busy};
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Machine {
    pub state: String,
    pub power: PowerState,
    pub size: String,
    #[serde(flatten)]
    pub hardware: Hardware,
    pub disks: Vec<MachineDisk>,
    pub interfaces: Vec<NetworkInterface>,
    pub public: Vec<IpAddr>,
    pub private: Vec<IpAddr>,
    pub is_removed_running: bool,
}

impl Resource for Machine {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;

    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(found: &Observation<Self>, change: &Change<'_>, provider: Provider) -> Standing {
        match (change, found.observed.power) {
            (Change::Retain(_) | Change::Power(Power::Off | Power::Cut), PowerState::Deleting | PowerState::Deleted) => Standing::Settled,
            (_, PowerState::Deleting | PowerState::Deleted) => Standing::Refused(Refusal::State("it is being deleted")),
            (Change::Power(Power::Off | Power::Cut), PowerState::Unknown) if found.failure.is_some() => Standing::Settled,
            (Change::Power(Power::Cut), PowerState::Starting | PowerState::Running | PowerState::Stopping | PowerState::Halted | PowerState::Suspended) => Standing::Differs,
            (_, power) if power.is_settled() && is_busy(found) => Standing::Underway,
            (Change::Retain(disposition), _) if found.observed.disks.iter().all(|disk| disk.retention == disposition.for_disk(disk)) => Standing::Settled,
            (Change::Resize(size), _) if size.matches(&found.observed, provider) => Standing::Settled,
            (Change::Power(Power::On), PowerState::Running) | (Change::Power(Power::Off | Power::Cut), PowerState::Stopped) => Standing::Settled,
            (Change::Power(Power::On | Power::Off) | Change::Retain(_), PowerState::Starting | PowerState::Stopping) | (Change::Resize(_), PowerState::Stopping) => Standing::Underway,
            (Change::Retain(_), _)
            | (Change::Resize(_), PowerState::Stopped)
            | (Change::Power(Power::On), PowerState::Stopped | PowerState::Halted | PowerState::Suspended)
            | (Change::Power(Power::Off), PowerState::Running | PowerState::Halted | PowerState::Suspended) => Standing::Differs,
            (Change::Resize(_), _) => Standing::Refused(Refusal::State("it changes size while stopped")),
            (Change::Power(_), PowerState::Unknown) => Standing::Refused(Refusal::State("its power state is unknown")),
        }
    }

    fn removal(found: &Observation<Self>) -> Standing {
        match found.observed.power {
            PowerState::Deleted => Standing::Settled,
            PowerState::Deleting | PowerState::Stopping => Standing::Underway,
            PowerState::Stopped if is_busy(found) => Standing::Underway,
            PowerState::Stopped => Standing::Differs,
            PowerState::Starting | PowerState::Running | PowerState::Halted | PowerState::Suspended if found.observed.is_removed_running => Standing::Differs,
            PowerState::Unknown if found.failure.is_some() => Standing::Differs,
            _ => Standing::Refused(Refusal::State("it must be stopped first")),
        }
    }
}

impl fmt::Display for Machine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}, {}, {}", self.state, self.size, self.hardware)?;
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
    Deleted,
    Unknown,
}

impl PowerState {
    #[must_use]
    pub const fn is_settled(self) -> bool { matches!(self, Self::Running | Self::Halted | Self::Stopped | Self::Suspended) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineDisk {
    pub id: Option<String>,
    pub interface: Option<String>,
    pub retention: DiskRetention,
    pub boot: bool,
}

impl MachineDisk {
    #[cfg(any(feature = "aws", feature = "digitalocean", feature = "hostinger"))]
    pub(crate) const fn ephemeral() -> Self { Self { id: None, interface: None, retention: DiskRetention::Delete, boot: true } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
    pub launch: &'input Launch,
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "hostinger", feature = "incus"))]
impl<'input> Request<'input> {
    pub(crate) fn launch<Settings>(&self, provider: Provider) -> Result<&'input Settings, ProviderError>
    where &'input Settings: TryFrom<&'input Launch> {
        self.network.is_none_or(|network| network.provider == provider).ok_or_else(|| provider.refuse(self.name, "the network attachment belongs to another provider"))?;
        self.launch.try_into().map_err(|_| provider.refuse(self.name, "its launch settings belong to another provider"))
    }

    #[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "incus"))]
    pub(crate) fn joins(&self, provider: Provider, declared: Option<&'input str>, attached: fn(&NetworkAttachment) -> &str) -> Result<Option<&'input str>, ProviderError> {
        let names = |one: &str, other: &str| one.rsplit('/').zip(other.rsplit('/')).all(|(left, right)| is_same(provider, left, right));
        match (declared, self.network.map(attached)) {
            (Some(declared), Some(prepared)) if !names(declared, prepared) => Err(provider.refuse(declared, "the declared network differs from the prepared one")),
            (declared, prepared) => Ok(prepared.or(declared)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::From, derive_more::TryInto)]
#[try_into(ref)]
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
            Self::Named(name) => is_same(provider, name, &machine.size),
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
    pub const fn for_disk(self, disk: &MachineDisk) -> DiskRetention { if disk.boot { self.boot } else { self.data } }
}

// --- [FIRST_BOOT] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "incus"))]
impl Request<'_> {
    #[cfg(any(feature = "aws", feature = "digitalocean", feature = "incus"))]
    pub(crate) fn user_data(&self, user: &str) -> String {
        let settings = stated(serde_json::json!({
            "disable_root": user != "root",
            "users": [{
                "name": user,
                "lock_passwd": true,
                "sudo": "ALL=(ALL) NOPASSWD:ALL",
                "ssh_authorized_keys": [self.public_key]
            }],
            "runcmd": self.listens().map(|script| [script]),
        }));
        format!("#cloud-config\n{settings}\n")
    }

    pub(crate) fn listens(&self) -> Option<String> {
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
