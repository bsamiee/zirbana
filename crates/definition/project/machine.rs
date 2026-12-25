use core::num::NonZero;

use serde::Serialize;

use crate::environment::Scope;
use crate::errors::{Refusal, Site, led};
use crate::names::{Host, UserName, VariableName};
use crate::project::cycles;
use crate::provider::{aws, azure, digitalocean, google, hostinger, incus};
use crate::quantities::Duration;
use crate::reference::{Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record, words};

// --- [MODULES] -------------------------------------------------------------------------

pub mod assets;

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Machine available for deployment in an environment.", transform = builder(&["id", "capacity"]))]
pub struct Machine {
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

    pub(crate) fn check(&self, at: &Site, scope: &Scope<'_>) -> impl Iterator<Item = Refusal> + use<> {
        let (capacity, connection) = (at.key("capacity"), Site::from(&self.id).key("connection"));
        let Connection { user, port, private, .. } = &self.connection;
        let attached = || scope.environment.subnets_for(&self.id).any(|(network, _)| network.provider.as_ref().is_some_and(|provider| provider.hosts(&self.capacity)));
        let faults = match (self.capacity.offering(), &self.origin) {
            (None, origin) => [
                (*origin != Origin::Create).then(|| capacity.refuse("is reached over SSH, where no provider issues a native ID")),
                (user.is_some() || port.is_some() || private.is_some()).then(|| connection.refuse("`ssh` states the login and port of a machine no provider supplies")),
                None,
                None,
            ],
            (Some(Offering { launches: true, .. }), Origin::Existing(_) | Origin::Adopt(_)) => [Some(capacity.refuse("states launch options for a server that already exists")), None, None, None],
            (Some(offering @ Offering { launches: true, .. }), Origin::Create) => [
                offering.lacks.map(|lacks| capacity.clone().refuse(format!("needs {lacks}"))),
                offering.login.refuses(user.as_ref()).map(|reason| connection.key("user").refuse(reason)),
                port.filter(|port| offering.login == Login::Root && *port != Ssh::default_port()).map(|_| connection.key("port").refuse("needs a post-install script in the order that sets it")),
                (offering.unattached && !attached()).then(|| capacity.refuse("needs a native subnet or a network this environment attaches it to")),
            ],
            (Some(_), _) => [const { None }; 4],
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
    #[schemars(description = "Login on a provider's server. Defaults to `root`. AWS needs it stated. Azure, DigitalOcean and Google need one other than `root`, which Hostinger creates only by a post-install script.")]
    pub user: Option<UserName> = None,
    #[schemars(description = "SSH port on a provider's server. Defaults to 22. New servers listen on it from their first boot, on Hostinger only by a post-install script.")]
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
    #[schemars(description = "Maximum concurrent commands on the connection. Defaults to 10, the limit of an OpenSSH server that states none.")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Login {
    Any,
    Root,
    Stated,
    Unprivileged,
}

impl Login {
    fn refuses(self, user: Option<&UserName>) -> Option<&'static str> {
        let is_root = user.is_none_or(|user| *user == UserName::default());
        match self {
            Self::Any => None,
            Self::Root => (!is_root).then_some("needs a post-install script in the order that creates it"),
            Self::Stated => user.is_none().then_some("needs the login its image or launch supplies"),
            Self::Unprivileged => is_root.then_some("needs a login other than `root`, which a new server of this provider does not accept"),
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check_jumps(scope: &Scope<'_>) -> impl Iterator<Item = Refusal> {
    let jumps = || scope.environment.machines.iter().filter_map(|machine| Some((&machine.id, machine.connection.jump.as_ref()?)));
    let looped = cycles(jumps());
    jumps().filter_map(move |(id, jump)| {
        let circular = || looped.contains(&id).then(|| "its jump machines lead back to itself".to_owned());
        Some(Site::from(id).keys(&["connection", "jump"]).refuse(scope.absent(jump).or_else(circular)?))
    })
}
