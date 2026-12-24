use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::environment::Environment;
use crate::errors::{Refusal, Site};
use crate::names::{Host, UserName, VariableName};
use crate::project::cycles;
use crate::provider::{aws, azure, digitalocean, google, hostinger, incus};
use crate::quantities::{Duration, Size};
use crate::reference::{Address, Id, Kind, Origin, ResourceOptions};
use crate::schema::{Annotation, builder};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Machine available for deployment in an environment.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "machine", module: "zirbana", positional: vec!["id", "capacity"] })]
pub struct Machine {
    #[schemars(description = "Unique machine name within the backend. The serialized ID starts with `machine:`.")]
    #[schemars(transform = Annotation::Identity)]
    pub id: Id<{ Kind::Machine }>,
    #[schemars(description = "Server at a provider, or an existing machine reached over SSH.")]
    pub capacity: Capacity,
    #[schemars(description = "SSH login, authentication, host verification, routing, and connection settings.")]
    #[serde(default)]
    pub connection: Connection = Connection { .. },
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl Machine {
    #[must_use]
    pub const fn new(id: Id<{ Kind::Machine }>, capacity: Capacity) -> Self { Self { id, capacity, .. } }

    #[must_use]
    pub const fn uses_ssh(&self) -> bool { matches!(self.capacity, Capacity::Ssh(_)) || self.origin.id().is_some() || self.capacity.launches() }

    #[must_use]
    pub fn server_connection(&self) -> Option<ServerConnection> {
        let Connection { user, port, private, .. } = &self.connection;
        let unpublished = match &self.capacity {
            Capacity::Aws(spec) => spec.public_ip == Some(false),
            Capacity::Google(spec) => !spec.external_ip,
            Capacity::Incus(_) => true,
            Capacity::Ssh(_) | Capacity::Digitalocean(_) | Capacity::Azure(_) | Capacity::Hostinger(_) => false,
        };
        let server = !matches!(self.capacity, Capacity::Ssh(_)) && self.uses_ssh();
        server.then(|| ServerConnection { user: user.clone().unwrap_or_default(), port: port.unwrap_or(Ssh::default_port()), private: private.unwrap_or(unpublished && self.origin == Origin::Create) })
    }

    pub(crate) fn check(&self, at: &Site, environment: &Environment) -> impl Iterator<Item = Refusal> + use<> {
        let connection = Site::from(&self.id).key("connection");
        let Connection { user, port, private, .. } = &self.connection;
        let refuse = |field: &str, reason: &str| Some(at.key(field).refuse(reason));
        let creates = self.origin == Origin::Create && self.capacity.launches();
        let attached = || environment.subnets_for(&self.id).any(|(network, _)| network.provider.as_ref().is_some_and(|provider| provider.hosts(&self.capacity)));
        let unbound = |native: bool| (creates && !native && !attached()).then(|| at.key("capacity").refuse("needs a native subnet or a network this environment attaches it to"));
        let login = |allowed: fn(&UserName) -> bool| (creates && !user.as_ref().is_some_and(allowed)).then(|| connection.key("user").refuse("needs the login its image or launch supplies"));
        let named = |given: &UserName| *given != UserName::default();
        let faults = match &self.capacity {
            Capacity::Ssh(_) => [
                (self.origin != Origin::Create).then(|| at.key("capacity").refuse("is reached over SSH, where no provider issues a native ID")),
                (user.is_some() || port.is_some() || private.is_some()).then(|| connection.clone().refuse("`ssh` states the login and port of a machine no provider supplies")),
            ],
            Capacity::Digitalocean(spec) if creates && spec.region.is_none() => [refuse("capacity", "needs a DigitalOcean region"), None],
            Capacity::Hostinger(spec) if creates && spec.data_center.is_none() => [refuse("capacity", "needs a Hostinger data center"), None],
            Capacity::Aws(spec) => [login(|_| true), unbound(spec.subnet.is_some())],
            Capacity::Google(spec) => [login(named), unbound(spec.network.is_some() || spec.subnetwork.is_some())],
            Capacity::Azure(spec) => [login(named), if creates && spec.resource_group.is_none() { refuse("capacity", "needs an Azure resource group") } else { None }],
            Capacity::Digitalocean(_) | Capacity::Hostinger(_) | Capacity::Incus(_) => [None, None],
        };
        let unlocated = (self.origin.id().is_some() && self.capacity.launches()).then(|| at.key("capacity").refuse("states launch options for a server that already exists"));
        faults.into_iter().flatten().chain(unlocated)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Existing machine reached over SSH. The login user must have passwordless sudo. By default, use the private key stored under the machine name.")]
#[serde(deny_unknown_fields)]
pub struct Ssh {
    #[schemars(description = "Hostname or IP address of the SSH server.")]
    pub host: Host,
    #[schemars(description = "SSH username. Defaults to `root`.")]
    #[serde(default)]
    pub user: UserName,
    #[schemars(description = "SSH port. Defaults to 22.")]
    #[serde(default = "Ssh::default_port")]
    pub port: NonZero<u16> = Self::default_port(),
}

impl Ssh {
    #[must_use]
    pub const fn default_port() -> NonZero<u16> { const { NonZero::new(22).unwrap() } }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ServerConnection {
    pub user: UserName,
    pub port: NonZero<u16>,
    pub private: bool,
}

// --- [CONNECTION]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "MachineConnection", description = "SSH authentication, host verification, and connection settings.")]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Connection {
    #[schemars(description = "Login on a provider's server. Defaults to `root`. AWS, Azure and Google need the login their image or launch supplies.")]
    pub user: Option<UserName> = None,
    #[schemars(description = "SSH port on a provider's server. Defaults to 22.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Use a private address reachable from the engine. Defaults to the kind of address the server has.")]
    pub private: Option<bool> = None,
    #[schemars(description = "SSH login identity. Defaults to the private key stored under the machine name.")]
    pub identity: Option<Identity> = None,
    #[schemars(description = "Expected SSH host key or certificate authority. Omit to record the host key on the first apply and require it on later connections.")]
    pub host: Option<HostIdentity> = None,
    #[schemars(description = "Machine in this environment to use as an SSH jump host.")]
    pub jump: Option<Id<{ Kind::Machine }>> = None,
    #[schemars(description = "Timeout for connecting and authenticating. Defaults to 30 seconds.")]
    pub timeout: Duration = Duration::from_secs(const { NonZero::new(30).unwrap() }),
    #[schemars(description = "Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds.")]
    pub keepalive: Duration = Duration::from_secs(const { NonZero::new(15).unwrap() }),
    #[schemars(description = "Consecutive unanswered keepalives before disconnecting. Defaults to 3.")]
    pub unanswered: NonZero<u16> = const { NonZero::new(3).unwrap() },
    #[schemars(description = "Maximum concurrent commands and streams on the connection. Defaults to workload demand, subject to the server's session limit.")]
    pub sessions: Option<NonZero<u16>> = None,
    #[schemars(description = "SSH algorithm preferences, ordered from most preferred to least preferred.")]
    pub algorithms: Algorithms = Algorithms { .. },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "SshIdentity", description = "Alternative SSH credentials for signing in to the machine.")]
#[serde(deny_unknown_fields)]
pub enum Identity {
    #[serde(rename = "sshAgent")]
    #[schemars(description = "Authenticate through a local SSH agent.")]
    #[schemars(transform = builder(&[]))]
    Agent {
        #[schemars(description = "OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent.")]
        key: Option<String>,
        #[schemars(description = "SSH agent socket path. Defaults to `SSH_AUTH_SOCK`.")]
        socket: Option<String>,
    },
    #[serde(rename = "sshCertificate")]
    #[schemars(description = "OpenSSH user certificate for the private key stored under the machine name.")]
    #[schemars(transform = builder(&["certificate"]))]
    Certificate {
        #[schemars(description = "Contents of the OpenSSH user certificate file, usually named `-cert.pub`.")]
        certificate: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "OpenSSH host verification by pinned key or certificate authority.")]
#[serde(deny_unknown_fields)]
pub enum HostIdentity {
    #[schemars(description = "Expected OpenSSH host public key.")]
    #[serde(rename = "hostKey")]
    Key(String),
    #[schemars(description = "OpenSSH public key of the authority trusted to sign host certificates.")]
    #[serde(rename = "hostAuthority")]
    Authority(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "SshAlgorithms", description = "SSH algorithm preferences by category. Empty lists use the engine defaults.")]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Algorithms {
    pub key_exchange: Vec<String> = Vec::new(),
    pub host_key: Vec<String> = Vec::new(),
    pub cipher: Vec<String> = Vec::new(),
    pub mac: Vec<String> = Vec::new(),
    pub compression: Vec<String> = Vec::new(),
}

// --- [CAPACITY]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Server at a provider, or an existing machine reached over SSH.")]
pub enum Capacity {
    #[serde(rename = "ssh")]
    #[schemars(description = "Existing machine reached over SSH.")]
    #[schemars(transform = builder(&[]))]
    Ssh(Ssh),
    #[serde(rename = "digitalocean.droplet")]
    #[schemars(transform = builder(&[]))]
    Digitalocean(digitalocean::Droplet),
    #[serde(rename = "aws.ec2")]
    #[schemars(transform = builder(&[]))]
    Aws(aws::Ec2),
    #[serde(rename = "azure.virtualMachine")]
    #[schemars(transform = builder(&[]))]
    Azure(azure::VirtualMachine),
    #[serde(rename = "google.compute")]
    #[schemars(transform = builder(&[]))]
    Google(google::Compute),
    #[serde(rename = "hostinger.vps")]
    #[schemars(transform = builder(&[]))]
    Hostinger(hostinger::Vps),
    #[serde(rename = "incus.machine")]
    #[schemars(transform = builder(&[]))]
    Incus(incus::Machine),
}

impl Capacity {
    #[must_use]
    pub const fn launches(&self) -> bool {
        match self {
            Self::Ssh(_) => false,
            Self::Digitalocean(spec) => spec.image.is_some(),
            Self::Aws(spec) => spec.ami.is_some(),
            Self::Azure(spec) => spec.image.is_some(),
            Self::Google(spec) => spec.image.is_some(),
            Self::Hostinger(spec) => spec.order.is_some(),
            Self::Incus(spec) => spec.image.is_some(),
        }
    }

    #[must_use]
    pub fn credential_scope(&self) -> Option<&VariableName> { self.provider_scope()?.credential }

    #[must_use]
    pub fn provider_scope(&self) -> Option<ProviderScope<'_>> {
        let (credential, location) = match self {
            Self::Ssh(_) => return None,
            Self::Digitalocean(spec) => (&spec.credential, ProviderLocation::Digitalocean { region: spec.region.as_deref() }),
            Self::Aws(spec) => (&spec.credential, ProviderLocation::Aws { region: &spec.region, zone: spec.zone.as_deref() }),
            Self::Azure(spec) => (&spec.credential, ProviderLocation::Azure { subscription: &spec.subscription, region: &spec.region, zone: spec.zone.as_deref() }),
            Self::Google(spec) => (&spec.credential, ProviderLocation::Google { project: &spec.project, zone: &spec.zone }),
            Self::Hostinger(spec) => (&spec.credential, ProviderLocation::Hostinger { data_center: spec.data_center }),
            Self::Incus(spec) => (&spec.credential, ProviderLocation::Incus { endpoint: &spec.endpoint, project: &spec.project }),
        };
        Some(ProviderScope { credential: credential.as_ref(), location })
    }
}

impl fmt::Display for Capacity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ssh(ssh) => write!(f, "SSH {}@{}", ssh.user.as_ref(), ssh.host.as_ref()),
            Self::Digitalocean(server) => {
                write!(f, "DigitalOcean {}", server.size)?;
                server.region.as_ref().map_or(Ok(()), |region| write!(f, " in {region}"))
            }
            Self::Aws(instance) => write!(f, "AWS EC2 {} in {}", instance.instance_type, instance.zone.as_deref().unwrap_or(&instance.region)),
            Self::Azure(vm) => {
                write!(f, "Azure VM {} in {}", vm.size, vm.region)?;
                vm.zone.as_ref().map_or(Ok(()), |zone| write!(f, " zone {zone}"))
            }
            Self::Google(vm) => write!(f, "Google Cloud Compute Engine {} in {}/{}", vm.machine_type, vm.project, vm.zone),
            Self::Hostinger(vps) => {
                write!(f, "Hostinger VPS {}", vps.plan)?;
                vps.data_center.map_or(Ok(()), |center| write!(f, " in data center {center}"))
            }
            Self::Incus(machine) => write!(f, "Incus project {}", machine.project),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ProviderScope<'machine> {
    pub credential: Option<&'machine VariableName>,
    pub location: ProviderLocation<'machine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ProviderLocation<'machine> {
    Aws { region: &'machine str, zone: Option<&'machine str> },
    Azure { subscription: &'machine str, region: &'machine str, zone: Option<&'machine str> },
    Digitalocean { region: Option<&'machine str> },
    Google { project: &'machine str, zone: &'machine str },
    Hostinger { data_center: Option<NonZero<u64>> },
    Incus { endpoint: &'machine incus::Endpoint, project: &'machine str },
}

impl<'machine> ProviderLocation<'machine> {
    #[must_use]
    pub const fn zone(self) -> Option<&'machine str> {
        match self {
            Self::Aws { zone, .. } | Self::Azure { zone, .. } => zone,
            Self::Google { zone, .. } => Some(zone),
            Self::Digitalocean { .. } | Self::Hostinger { .. } | Self::Incus { .. } => None,
        }
    }
}

// --- [RETIREMENT]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "RetireMachine", transform = Annotation::Builder { name: "retireMachine", module: "zirbana", positional: vec!["machine", "capacity", "providerId"] })]
pub struct Retirement {
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Account and location of the server to retire.")]
    pub capacity: Capacity,
    #[schemars(description = "Provider-assigned ID of the server to retire. The environment must already manage it.")]
    pub provider_id: String,
    #[serde(default)]
    pub storage: StorageDisposition,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum StorageDisposition {
    #[default]
    Retain,
    Delete,
}

// --- [THIS_COMPUTER]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Configuration for Docker on the development computer.")]
#[serde(deny_unknown_fields)]
pub struct Docker {
    #[schemars(description = "Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Memory for the Linux guest on macOS. Omit to use Lima's default.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "Automatic Docker startup policy. Omit to start Docker on first use.")]
    pub start: Option<DockerStart> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Automatic Docker startup policy for the development computer.")]
#[serde(rename_all = "lowercase")]
pub enum DockerStart {
    #[schemars(description = "Start when the user signs in.")]
    Login,
}

// --- [ASSETS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asset<'environment> {
    Disk(&'environment Disk),
    Snapshot(&'environment DiskSnapshot),
    Address(&'environment ReservedAddress),
    Image(&'environment Image),
}

impl<'environment> Asset<'environment> {
    const fn supported_by(self, capacity: &Capacity) -> bool { !matches!(capacity, Capacity::Ssh(_) | Capacity::Hostinger(_)) && !matches!((self, capacity), (Self::Address(_), Capacity::Incus(_))) }

    fn unsupported(self, capacity: &Capacity) -> impl Iterator<Item = &'static str> {
        let placement = match (self, capacity) {
            (Self::Disk(Disk { placement: Some(DiskPlacement::ResourceGroup(_)), .. }) | Self::Address(ReservedAddress { resource_group: Some(_), .. }), Capacity::Azure(_))
            | (Self::Disk(Disk { placement: Some(DiskPlacement::StoragePool(_)), .. }), Capacity::Incus(_)) => None,
            (Self::Disk(Disk { placement: Some(_), .. }), _) => Some("placement"),
            (Self::Address(ReservedAddress { resource_group: Some(_), .. }), _) => Some("resourceGroup"),
            _ => None,
        };
        let attachment = match (self, capacity) {
            (Self::Disk(Disk { slot: Some(DiskSlot::Lun(_)), .. }), Capacity::Aws(_) | Capacity::Google(_) | Capacity::Incus(_) | Capacity::Digitalocean(_))
            | (Self::Disk(Disk { slot: Some(DiskSlot::Device(_)), .. }), Capacity::Azure(_) | Capacity::Digitalocean(_)) => Some("slot"),
            (Self::Address(ReservedAddress { interface: Some(_), .. }), Capacity::Digitalocean(_)) => Some("interface"),
            _ => None,
        };
        let family = matches!((self, capacity), (Self::Address(ReservedAddress { family: AddressFamily::Ipv6, origin: Origin::Create, .. }), Capacity::Aws(_) | Capacity::Google(_)));
        [placement, attachment, family.then_some("family")].into_iter().flatten()
    }

    const fn unstated(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Disk(Disk { size: None, origin: Origin::Create, .. }) => Some(("size", "a new disk needs a size")),
            Self::Disk(Disk { snapshot: Some(_), origin: Origin::Existing(_) | Origin::Adopt(_), .. }) => Some(("snapshot", "a disk that already exists holds its own data")),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::Machine(_), origin: Origin::Create, .. }) => Some(("source", "a new snapshot captures a disk")),
            _ => None,
        }
    }

    #[must_use]
    pub fn compatible_with(self, source: ProviderLocation<'_>, target: ProviderLocation<'_>) -> bool {
        match (source, target) {
            (ProviderLocation::Aws { region, zone }, ProviderLocation::Aws { region: owner, zone: other }) =>
                region == owner && (!matches!(self, Self::Disk(_)) || zone.zip(other).is_none_or(|(left, right)| left == right || left.starts_with(region) != right.starts_with(region))),
            (ProviderLocation::Azure { subscription, region, zone }, ProviderLocation::Azure { subscription: account, region: owner, zone: other }) =>
                subscription.eq_ignore_ascii_case(account) && region.eq_ignore_ascii_case(owner) && (!matches!(self, Self::Disk(_)) || zone == other),
            (ProviderLocation::Digitalocean { region }, ProviderLocation::Digitalocean { region: owner }) => region.zip(owner).is_none_or(|(left, right)| left == right),
            (ProviderLocation::Google { project, zone }, ProviderLocation::Google { project: account, zone: other }) =>
                project == account && (matches!(self, Self::Snapshot(_) | Self::Image(_)) || zone == other),
            (ProviderLocation::Incus { endpoint, project }, ProviderLocation::Incus { endpoint: owner, project: account }) => endpoint == owner && project == account,
            _ => false,
        }
    }

    #[must_use]
    pub const fn credential_scope(self) -> Option<&'environment VariableName> {
        match self {
            Self::Disk(spec) => spec.credential.as_ref(),
            Self::Snapshot(spec) => spec.credential.as_ref(),
            Self::Address(spec) => spec.credential.as_ref(),
            Self::Image(_) => None,
        }
    }

    #[must_use]
    pub fn address(self) -> Address {
        match self {
            Self::Disk(spec) => Address::from(&spec.id),
            Self::Snapshot(spec) => Address::from(&spec.id),
            Self::Address(spec) => Address::from(&spec.id),
            Self::Image(spec) => Address::from(&spec.id),
        }
    }

    #[must_use]
    pub const fn origin(self) -> &'environment Origin {
        match self {
            Self::Disk(Disk { origin, .. }) | Self::Snapshot(DiskSnapshot { origin, .. }) | Self::Address(ReservedAddress { origin, .. }) | Self::Image(Image { origin, .. }) => origin,
        }
    }

    #[must_use]
    pub fn dependency(self) -> Option<Address> {
        match self {
            Self::Disk(Disk { snapshot: Some(snapshot), .. }) => Some(Address::from(snapshot)),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::Disk(disk), .. }) => Some(Address::from(disk)),
            Self::Disk(_) | Self::Snapshot(_) | Self::Address(_) | Self::Image(_) => None,
        }
    }

    #[must_use]
    pub const fn machine(self) -> Option<&'environment Id<{ Kind::Machine }>> {
        match self {
            Self::Disk(Disk { on, .. })
            | Self::Address(ReservedAddress { on, .. })
            | Self::Snapshot(DiskSnapshot { source: SnapshotSource::Machine(on), .. })
            | Self::Image(Image { machine: on, .. }) => Some(on),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::Disk(_), .. }) => None,
        }
    }

    #[must_use]
    pub const fn attachment(self) -> Option<&'environment Id<{ Kind::Machine }>> {
        match self {
            Self::Disk(Disk { on, detached: false, .. }) | Self::Address(ReservedAddress { on, detached: false, .. }) => Some(on),
            Self::Disk(_) | Self::Address(_) | Self::Snapshot(_) | Self::Image(_) => None,
        }
    }

    const fn holder(self) -> &'static str {
        match self {
            Self::Disk(_) | Self::Address(_) => "on",
            Self::Snapshot(_) => "source",
            Self::Image(_) => "machine",
        }
    }
}

// --- [DISKS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Block storage that outlives its machine.", transform = Annotation::Builder { name: "disk", module: "zirbana", positional: vec!["id"] })]
pub struct Disk {
    #[schemars(description = "Unique disk name within its environment. The serialized ID starts with `disk:`.", transform = Annotation::Identity)]
    pub id: Id<{ Kind::Disk }>,
    #[schemars(description = "Machine to attach the disk to. It also selects the provider account and location.")]
    pub on: Id<{ Kind::Machine }>,
    #[schemars(description = "Capacity. Required for a new disk. A larger size grows the disk.")]
    pub size: Option<Size> = None,
    #[schemars(description = "Snapshot whose contents a new disk starts with.")]
    pub snapshot: Option<Id<{ Kind::Snapshot }>> = None,
    #[schemars(description = "Keep the disk in the machine's location without attaching it.")]
    #[serde(default)]
    pub detached: bool = false,
    pub slot: Option<DiskSlot> = None,
    pub placement: Option<DiskPlacement> = None,
    #[schemars(description = "Credential variable prefix for the disk. Omit to use the account selected by `on`.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(description = "Position at which the provider attaches the disk.")]
pub enum DiskSlot {
    Device(String),
    Lun(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(description = "Azure resource group or Incus storage pool that holds the disk.")]
pub enum DiskPlacement {
    ResourceGroup(String),
    StoragePool(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Point-in-time copy of a disk.", transform = Annotation::Builder { name: "diskSnapshot", module: "zirbana", positional: vec!["id", "source"] })]
pub struct DiskSnapshot {
    #[schemars(description = "Unique snapshot name within its environment. The serialized ID starts with `snapshot:`.", transform = Annotation::Identity)]
    pub id: Id<{ Kind::Snapshot }>,
    pub source: SnapshotSource,
    #[schemars(description = "Credential variable prefix for the snapshot. Omit to use the account selected by `source`.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(untagged, expecting = "expected a declared disk to capture, or the machine in whose account and location an existing snapshot is")]
#[schemars(description = "Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it.")]
pub enum SnapshotSource {
    Disk(Id<{ Kind::Disk }>),
    Machine(Id<{ Kind::Machine }>),
}

// --- [ADDRESSES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Public address that outlives its machine.", transform = Annotation::Builder { name: "reservedAddress", module: "zirbana", positional: vec!["id"] })]
pub struct ReservedAddress {
    #[schemars(description = "Unique address name within its environment. The serialized ID starts with `address:`.", transform = Annotation::Identity)]
    pub id: Id<{ Kind::Address }>,
    #[schemars(description = "Machine to assign the address to. It also selects the provider account and location.")]
    pub on: Id<{ Kind::Machine }>,
    #[schemars(description = "Address family of a new address. Defaults to IPv4.")]
    #[serde(default)]
    pub family: AddressFamily = AddressFamily::Ipv4,
    #[schemars(description = "Reserve the address in the machine's location without assigning it.")]
    #[serde(default)]
    pub detached: bool = false,
    #[schemars(description = "Provider network interface ID. Specify it when the machine has no unique primary interface.")]
    pub interface: Option<String> = None,
    #[schemars(description = "Azure resource group for the public address. Omit elsewhere.")]
    #[serde(rename = "resourceGroup")]
    pub resource_group: Option<String> = None,
    #[schemars(description = "Credential variable prefix for the address. Omit to use the account selected by `on`.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AddressFamily {
    #[default]
    Ipv4,
    Ipv6,
}

// --- [IMAGES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "MachineImage", description = "Machine image captured from a boot disk.")]
#[schemars(transform = Annotation::Builder { name: "machineImage", module: "zirbana", positional: vec!["id", "machine"] })]
pub struct Image {
    #[schemars(description = "Unique image name within its environment. The serialized ID starts with `image:`.", transform = Annotation::Identity)]
    pub id: Id<{ Kind::Image }>,
    #[schemars(description = "Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location.")]
    pub machine: Id<{ Kind::Machine }>,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check_assets(environment: &Environment) -> Vec<Refusal> {
    let machines = environment.machines.iter().map(|machine| (&machine.id, machine)).collect::<BTreeMap<_, _>>();
    let assets = &environment.assets().map(|asset| (asset.address(), asset)).collect::<BTreeMap<_, _>>();
    let origin = |asset: Asset<'_>| {
        let machine = machines.get(asset.machine()?).filter(|machine| asset.supported_by(&machine.capacity))?;
        let ProviderScope { credential, location } = machine.capacity.provider_scope()?;
        Some((&machine.capacity, asset.credential_scope().or(credential).cloned(), location))
    };
    let looped = &cycles(assets.iter().filter_map(|(address, asset)| assets.get_key_value(&asset.dependency()?).map(|(target, _)| (address, target))));
    let refused = environment.asset_sites().flat_map(|(at, asset)| {
        let address = asset.address();
        let located = origin(asset);
        let unheld = asset.machine().and_then(|id| match machines.get(id) {
            None => Some(format!("`{}` holds no `{id}`", environment.id)),
            Some(machine) if !asset.supported_by(&machine.capacity) => Some(format!("{} has no `{address}`", machine.capacity)),
            Some(_) => None,
        });
        let source = asset.dependency().and_then(|dependency| {
            let Some(&source) = assets.get(&dependency) else { return Some(format!("`{}` holds no `{dependency}`", environment.id)) };
            let place = source.dependency().map_or(Some(source), |target| assets.get(&target).copied());
            let apart = located.as_ref().zip(place.and_then(origin)).is_some_and(|((_, credential, location), (_, held, from))| *credential != held || !source.compatible_with(from, *location));
            let circular = looped.contains(&address).then(|| format!("`{address}` is made from itself"));
            circular.or_else(|| apart.then(|| format!("`{dependency}` is at another provider, account or location than `{address}`")))
        });
        let field = if matches!(asset, Asset::Disk(_)) { "snapshot" } else { "source" };
        let options = located.iter().flat_map(|(capacity, ..)| asset.unsupported(capacity)).map(|option| (option, format!("`{address}` takes no such option at its provider")));
        let unstated = asset.unstated().map(|(option, reason)| (option, reason.to_owned()));
        let faults = [unheld.map(|reason| (asset.holder(), reason)), source.map(|reason| (field, reason)), unstated].into_iter().flatten().chain(options);
        faults.map(|(option, reason)| at.key(option).refuse(reason)).collect::<Vec<_>>()
    });
    refused.collect()
}

pub(crate) fn check_jumps(environment: &Environment) -> impl Iterator<Item = Refusal> {
    let jumps = || environment.machines.iter().filter_map(|machine| Some((&machine.id, machine.connection.jump.as_ref()?)));
    let looped = cycles(jumps());
    jumps().filter_map(move |(id, jump)| {
        let reason = match environment.machines.iter().any(|machine| machine.id == *jump) {
            false => format!("`{}` holds no `{jump}`", environment.id),
            true if looped.contains(&id) => "its jump machines lead back to itself".to_owned(),
            true => return None,
        };
        Some(Site::from(id).keys(&["connection", "jump"]).refuse(reason))
    })
}
