use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Serialize;

use crate::environment::Environment;
use crate::errors::{Refusal, Site, led};
use crate::names::{Host, UserName, VariableName};
use crate::project::cycles;
use crate::provider::{aws, azure, digitalocean, google, hostinger, incus};
use crate::quantities::{Duration, Size};
use crate::reference::{Address, Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Machine available for deployment in an environment.", transform = builder(&["id", "capacity"]))]
pub struct Machine {
    #[schemars(description = "Unique machine name within the backend. The serialized ID starts with `machine:`.")]
    pub id: Id<{ Kind::Machine }>,
    #[schemars(description = "Server at a provider, or an existing machine reached over SSH.")]
    pub capacity: Capacity,
    #[schemars(description = "SSH login, authentication, host verification, routing, and connection settings.")]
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
    pub fn uses_ssh(&self) -> bool { self.origin.id().is_some() || self.capacity.offering().is_none_or(|offering| offering.launches) }

    #[must_use]
    pub fn server_connection(&self) -> Option<ServerConnection> {
        let Connection { user, port, private, .. } = &self.connection;
        let offering = self.capacity.offering().filter(|_| self.uses_ssh())?;
        let private = private.unwrap_or(offering.private && self.origin == Origin::Create);
        Some(ServerConnection { user: user.clone().unwrap_or_default(), port: port.unwrap_or(Ssh::default_port()), private })
    }

    pub(crate) fn check(&self, at: &Site, environment: &Environment) -> impl Iterator<Item = Refusal> + use<> {
        let (capacity, connection) = (at.key("capacity"), Site::from(&self.id).key("connection"));
        let Connection { user, port, private, .. } = &self.connection;
        let attached = || environment.subnets_for(&self.id).any(|(network, _)| network.provider.as_ref().is_some_and(|provider| provider.hosts(&self.capacity)));
        let faults = match (self.capacity.offering(), &self.origin) {
            (None, origin) => [
                (*origin != Origin::Create).then(|| capacity.refuse("is reached over SSH, where no provider issues a native ID")),
                (user.is_some() || port.is_some() || private.is_some()).then(|| connection.refuse("`ssh` states the login and port of a machine no provider supplies")),
                None,
            ],
            (Some(Offering { launches: true, .. }), Origin::Existing(_) | Origin::Adopt(_)) => [Some(capacity.refuse("states launch options for a server that already exists")), None, None],
            (Some(offering @ Offering { launches: true, .. }), Origin::Create) => [
                offering.lacks.map(|lacks| capacity.clone().refuse(format!("needs {lacks}"))),
                (!offering.login.accepts(user.as_ref())).then(|| connection.key("user").refuse("needs the login its image or launch supplies")),
                (offering.unattached && !attached()).then(|| capacity.refuse("needs a native subnet or a network this environment attaches it to")),
            ],
            (Some(_), _) => [const { None }; 3],
        };
        faults.into_iter().flatten()
    }
}

#[record(PartialOrd, Ord)]
#[schemars(description = "Existing machine reached over SSH. The login user must have passwordless sudo. By default, use the private key stored under the machine name.")]
pub struct Ssh {
    #[schemars(description = "Hostname or IP address of the SSH server.")]
    pub host: Host,
    #[schemars(description = "SSH username. Defaults to `root`.")]
    #[serde(default)]
    pub user: UserName,
    #[schemars(description = "SSH port. Defaults to 22.")]
    #[serde(default = "Ssh::default_port")]
    pub port: NonZero<u16>,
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

#[record(Default)]
#[schemars(rename = "MachineConnection", description = "SSH authentication, host verification, and connection settings.")]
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

#[record]
#[schemars(rename = "SshIdentity", description = "Alternative SSH credentials for signing in to the machine.")]
pub enum Identity {
    #[serde(rename = "sshAgent")]
    #[schemars(description = "Authenticate through a local SSH agent.", transform = builder(&[]))]
    Agent {
        #[schemars(description = "OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent.")]
        key: Option<String>,
        #[schemars(description = "SSH agent socket path. Defaults to `SSH_AUTH_SOCK`.")]
        socket: Option<String>,
    },
    #[serde(rename = "sshCertificate")]
    #[schemars(description = "OpenSSH user certificate for the private key stored under the machine name.", transform = builder(&["certificate"]))]
    Certificate {
        #[schemars(description = "Contents of the OpenSSH user certificate file, usually named `-cert.pub`.")]
        certificate: String,
    },
}

#[record]
#[schemars(description = "OpenSSH host verification by pinned key or certificate authority.")]
pub enum HostIdentity {
    #[schemars(description = "Expected OpenSSH host public key.")]
    #[serde(rename = "hostKey")]
    Key(String),
    #[schemars(description = "OpenSSH public key of the authority trusted to sign host certificates.")]
    #[serde(rename = "hostAuthority")]
    Authority(String),
}

#[record(Default)]
#[schemars(rename = "SshAlgorithms", description = "SSH algorithm preferences by category. Empty lists use the engine defaults.")]
pub struct Algorithms {
    pub key_exchange: Vec<String> = Vec::new(),
    pub host_key: Vec<String> = Vec::new(),
    pub cipher: Vec<String> = Vec::new(),
    pub mac: Vec<String> = Vec::new(),
    pub compression: Vec<String> = Vec::new(),
}

// --- [CAPACITY]

#[record(PartialOrd, Ord, derive_more::Display)]
#[schemars(description = "Server at a provider, or an existing machine reached over SSH.")]
pub enum Capacity {
    #[schemars(description = "Existing machine reached over SSH.", transform = builder(&[]))]
    #[display("SSH {}@{}", _0.user, _0.host)]
    Ssh(Ssh),
    #[serde(rename = "digitalocean.droplet")]
    #[schemars(transform = builder(&[]))]
    #[display("DigitalOcean {}{}", _0.size, led(" in ", _0.region.as_ref()))]
    Digitalocean(digitalocean::Droplet),
    #[serde(rename = "aws.ec2")]
    #[schemars(transform = builder(&[]))]
    #[display("AWS EC2 {} in {}", _0.instance_type, _0.zone.as_deref().unwrap_or(&_0.region))]
    Aws(aws::Ec2),
    #[serde(rename = "azure.virtualMachine")]
    #[schemars(transform = builder(&[]))]
    #[display("Azure VM {} in {}{}", _0.size, _0.region, led(" zone ", _0.zone.as_ref()))]
    Azure(azure::VirtualMachine),
    #[serde(rename = "google.compute")]
    #[schemars(transform = builder(&[]))]
    #[display("Google Cloud Compute Engine {} in {}/{}", _0.machine_type, _0.project, _0.zone)]
    Google(google::Compute),
    #[serde(rename = "hostinger.vps")]
    #[schemars(transform = builder(&[]))]
    #[display("Hostinger VPS {}{}", _0.plan, led(" in data center ", _0.data_center))]
    Hostinger(hostinger::Vps),
    #[serde(rename = "incus.machine")]
    #[schemars(transform = builder(&[]))]
    #[display("Incus project {}", _0.project)]
    Incus(incus::Machine),
}

impl Capacity {
    fn offering(&self) -> Option<Offering<'_>> {
        match self {
            Self::Ssh(_) => None,
            Self::Digitalocean(spec) => Some(spec.offering()),
            Self::Aws(spec) => Some(spec.offering()),
            Self::Azure(spec) => Some(spec.offering()),
            Self::Google(spec) => Some(spec.offering()),
            Self::Hostinger(spec) => Some(spec.offering()),
            Self::Incus(spec) => Some(spec.offering()),
        }
    }

    #[must_use]
    pub fn launches(&self) -> bool { self.offering().is_some_and(|offering| offering.launches) }

    #[must_use]
    pub fn credential_scope(&self) -> Option<&VariableName> { self.provider_scope()?.credential }

    #[must_use]
    pub fn provider_scope(&self) -> Option<ProviderScope<'_>> { self.offering().map(|offering| offering.scope) }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Offering<'machine> {
    pub(crate) scope: ProviderScope<'machine>,
    pub(crate) launches: bool,
    pub(crate) lacks: Option<&'static str> = None,
    pub(crate) login: Login = Login::Any,
    pub(crate) unattached: bool = false,
    pub(crate) private: bool = false,
    pub(crate) assets: &'static [Kind] = &[Kind::Disk, Kind::Snapshot, Kind::Address, Kind::Image],
    pub(crate) options: &'static [AssetOption] = &[],
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Login {
    Any,
    Stated,
    Unprivileged,
}

impl Login {
    fn accepts(self, user: Option<&UserName>) -> bool {
        match self {
            Self::Any => true,
            Self::Stated => user.is_some(),
            Self::Unprivileged => user.is_some_and(|user| *user != UserName::default()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssetOption {
    ResourceGroup,
    StoragePool,
    Device,
    Lun,
    Interface,
    Ipv6,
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

#[record]
#[schemars(rename = "RetireMachine", transform = builder(&["machine", "capacity", "providerId"]))]
pub struct Retirement {
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Account and location of the server to retire.")]
    pub capacity: Capacity,
    #[schemars(description = "Provider-assigned ID of the server to retire. The environment must already manage it.")]
    pub provider_id: String,
    pub storage: StorageDisposition = StorageDisposition::Retain,
}

#[words(Default)]
pub enum StorageDisposition {
    #[default]
    Retain,
    Delete,
}

// --- [THIS_COMPUTER]

#[record(Copy, Default)]
#[schemars(description = "Configuration for Docker on the development computer.")]
pub struct Docker {
    #[schemars(description = "Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Memory for the Linux guest on macOS. Omit to use Lima's default.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "Automatic Docker startup policy. Omit to start Docker on first use.")]
    pub start: Option<DockerStart> = None,
}

#[words]
#[schemars(description = "Automatic Docker startup policy for the development computer.")]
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
    fn options(self) -> impl Iterator<Item = (&'static str, AssetOption)> {
        let stated = match self {
            Self::Disk(Disk { slot, placement, .. }) => [
                slot.as_ref().map(|slot| ("slot", if matches!(slot, DiskSlot::Lun(_)) { AssetOption::Lun } else { AssetOption::Device })),
                placement.as_ref().map(|placement| ("placement", if matches!(placement, DiskPlacement::ResourceGroup(_)) { AssetOption::ResourceGroup } else { AssetOption::StoragePool })),
                None,
            ],
            Self::Address(ReservedAddress { resource_group, interface, family, origin, .. }) => [
                resource_group.as_ref().map(|_| ("resourceGroup", AssetOption::ResourceGroup)),
                interface.as_ref().map(|_| ("interface", AssetOption::Interface)),
                (*family == AddressFamily::Ipv6 && *origin == Origin::Create).then_some(("family", AssetOption::Ipv6)),
            ],
            Self::Snapshot(_) | Self::Image(_) => [None; 3],
        };
        stated.into_iter().flatten()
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

#[record]
#[schemars(description = "Block storage that outlives its machine.", transform = builder(&["id"]))]
pub struct Disk {
    #[schemars(description = "Unique disk name within its environment. The serialized ID starts with `disk:`.")]
    pub id: Id<{ Kind::Disk }>,
    #[schemars(description = "Machine to attach the disk to. It also selects the provider account and location.")]
    pub on: Id<{ Kind::Machine }>,
    #[schemars(description = "Capacity. Required for a new disk. A larger size grows the disk.")]
    pub size: Option<Size> = None,
    #[schemars(description = "Snapshot whose contents a new disk starts with.")]
    pub snapshot: Option<Id<{ Kind::Snapshot }>> = None,
    #[schemars(description = "Keep the disk in the machine's location without attaching it.")]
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

#[record]
#[schemars(description = "Position at which the provider attaches the disk.")]
pub enum DiskSlot {
    Device(String),
    Lun(u32),
}

#[record]
#[schemars(description = "Azure resource group or Incus storage pool that holds the disk.")]
pub enum DiskPlacement {
    ResourceGroup(String),
    StoragePool(String),
}

#[record]
#[schemars(description = "Point-in-time copy of a disk.", transform = builder(&["id", "source"]))]
pub struct DiskSnapshot {
    #[schemars(description = "Unique snapshot name within its environment. The serialized ID starts with `snapshot:`.")]
    pub id: Id<{ Kind::Snapshot }>,
    pub source: SnapshotSource,
    #[schemars(description = "Credential variable prefix for the snapshot. Omit to use the account selected by `source`.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record]
#[serde(untagged, expecting = "expected a declared disk to capture, or the machine in whose account and location an existing snapshot is")]
#[schemars(description = "Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it.")]
pub enum SnapshotSource {
    Disk(Id<{ Kind::Disk }>),
    Machine(Id<{ Kind::Machine }>),
}

// --- [ADDRESSES]

#[record]
#[schemars(description = "Public address that outlives its machine.", transform = builder(&["id"]))]
pub struct ReservedAddress {
    #[schemars(description = "Unique address name within its environment. The serialized ID starts with `address:`.")]
    pub id: Id<{ Kind::Address }>,
    #[schemars(description = "Machine to assign the address to. It also selects the provider account and location.")]
    pub on: Id<{ Kind::Machine }>,
    #[schemars(description = "Address family of a new address. Defaults to IPv4.")]
    pub family: AddressFamily = AddressFamily::Ipv4,
    #[schemars(description = "Reserve the address in the machine's location without assigning it.")]
    pub detached: bool = false,
    #[schemars(description = "Provider network interface ID. Specify it when the machine has no unique primary interface.")]
    pub interface: Option<String> = None,
    #[schemars(description = "Azure resource group for the public address. Omit elsewhere.")]
    pub resource_group: Option<String> = None,
    #[schemars(description = "Credential variable prefix for the address. Omit to use the account selected by `on`.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[words(Default)]
pub enum AddressFamily {
    #[default]
    Ipv4,
    Ipv6,
}

// --- [IMAGES]

#[record]
#[schemars(rename = "MachineImage", description = "Machine image captured from a boot disk.", transform = builder(&["id", "machine"]))]
pub struct Image {
    #[schemars(description = "Unique image name within its environment. The serialized ID starts with `image:`.")]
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
    let assets = &environment.assets().map(|asset| (asset.address(), asset)).collect::<BTreeMap<_, _>>();
    let offered = |asset: Asset<'_>| {
        let offering = environment.machine(asset.machine()?)?.capacity.offering().filter(|offering| offering.assets.contains(&asset.address().kind()))?;
        Some((asset.credential_scope().or(offering.scope.credential).cloned(), offering))
    };
    let looped = &cycles(assets.iter().filter_map(|(address, asset)| assets.get_key_value(&asset.dependency()?).map(|(target, _)| (address, target))));
    let refused = environment.asset_sites().flat_map(|(at, asset)| {
        let address = asset.address();
        let held = offered(asset);
        let unheld = asset.machine().and_then(|id| match environment.machine(id) {
            None => environment.absent(id),
            Some(machine) => held.is_none().then(|| format!("{} has no `{address}`", machine.capacity)),
        });
        let source = asset.dependency().and_then(|dependency| {
            let Some(&source) = assets.get(&dependency) else { return environment.absent(dependency) };
            let place = source.dependency().map_or(Some(source), |target| assets.get(&target).copied());
            let apart = held
                .as_ref()
                .zip(place.and_then(offered))
                .is_some_and(|((credential, offering), (owner, from))| *credential != owner || !source.compatible_with(from.scope.location, offering.scope.location));
            let circular = looped.contains(&address).then(|| format!("`{address}` is made from itself"));
            circular.or_else(|| apart.then(|| format!("`{dependency}` is at another provider, account or location than `{address}`")))
        });
        let options = held.iter().flat_map(|(_, offering)| asset.options().filter(|(_, option)| !offering.options.contains(option)));
        let options = options.map(|(field, _)| (field, format!("`{address}` takes no such option at its provider"))).collect_vec();
        let unstated = asset.unstated().map(|(field, reason)| (field, reason.to_owned()));
        let origin = if matches!(asset, Asset::Disk(_)) { "snapshot" } else { "source" };
        let faults = [unheld.map(|reason| (asset.holder(), reason)), source.map(|reason| (origin, reason)), unstated];
        faults.into_iter().flatten().chain(options).map(move |(field, reason)| at.key(field).refuse(reason))
    });
    refused.collect()
}

pub(crate) fn check_jumps(environment: &Environment) -> impl Iterator<Item = Refusal> {
    let jumps = || environment.machines.iter().filter_map(|machine| Some((&machine.id, machine.connection.jump.as_ref()?)));
    let looped = cycles(jumps());
    jumps().filter_map(move |(id, jump)| {
        let circular = || looped.contains(&id).then(|| "its jump machines lead back to itself".to_owned());
        Some(Site::from(id).keys(&["connection", "jump"]).refuse(environment.absent(jump).or_else(circular)?))
    })
}
