use core::num::NonZero;

use serde::Serialize;

use self::upkeep::Upkeep;
use crate::environment::Scope;
use crate::errors::{Refusal, Site, prefixed};
use crate::names::{Host, UserName, VariableName, text};
use crate::project::cycles;
use crate::provider::{ProviderName, aws, azure, digitalocean, google, hostinger, incus};
use crate::quantities::{Duration, Size};
use crate::reference::{Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record, words};

// --- [MODULES] -------------------------------------------------------------------------

pub mod assets;
pub mod upkeep;

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Machine available for deployment in an environment.", transform = builder(&["id", "capacity"]))]
pub struct Machine {
    pub id: Id<{ Kind::Machine }>,
    #[schemars(description = "Server at a provider, or an existing machine reached over SSH.")]
    pub capacity: Capacity,
    #[schemars(description = "SSH login, authentication, host verification, routing, and connection settings.")]
    pub connection: Connection = Connection { .. },
    #[serde(skip_serializing_if = "Upkeep::is_empty")]
    pub upkeep: Upkeep = Upkeep { .. },
    #[schemars(description = "Boot disk for a new AWS, Azure, Google Cloud or Incus machine.")]
    pub boot: Option<BootDisk> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record]
#[schemars(description = "Capacity and optional provider disk type for the boot disk of a new machine.")]
pub struct BootDisk {
    pub size: Size,
    #[schemars(description = "Provider disk type. Incus uses the type of its storage pool. Azure boot disks take no provisioned IOPS or throughput.")]
    pub kind: Option<assets::DiskKind> = None,
}

impl Machine {
    #[must_use]
    pub fn reach(&self) -> Reach<'_> {
        let login = |user: &Option<UserName>, port: Option<NonZero<u16>>| ServerConnection { user: user.clone().unwrap_or_default(), port: port.unwrap_or(Ssh::default_port()), private: None };
        let server = |private| ServerConnection { private, ..login(&self.connection.user, self.connection.port) };
        match (&self.capacity, &self.origin) {
            (Capacity::Ssh(Ssh { host, user, port }), _) => Reach::Direct(host, login(user, *port)),
            (_, Origin::Existing(_) | Origin::Adopt(_)) => Reach::Found(server(self.connection.private)),
            (capacity, Origin::Create) => match capacity.offering().filter(|offering| offering.launches) {
                Some(offering) => Reach::Created(server(self.connection.private.or(Some(offering.private)))),
                None => Reach::Priced,
            },
        }
    }

    #[must_use]
    pub fn server(&self) -> Option<ServerConnection> { if let Reach::Created(login) | Reach::Found(login) = self.reach() { Some(login) } else { None } }

    pub(crate) fn check<'machine>(&'machine self, at: &Site, scope: &Scope<'_>) -> impl Iterator<Item = Refusal> + use<'machine> {
        let Self { id, capacity, connection: Connection { user, port, private, .. }, origin, .. } = self;
        let (is_direct, exists) = (matches!(capacity, Capacity::Ssh(_)), origin.id().is_some());
        let launched = capacity.offering().filter(|offering| offering.launches);
        let created = launched.filter(|_| !exists);
        let is_attached = || scope.environment.subnets_for(id).any(|(network, _)| network.provider.as_ref().is_some_and(|provider| provider.hosts(capacity)));

        let issued = (is_direct && exists).then(|| format!("`{id}` is reached over SSH, where no provider issues a native ID. Drop `existing` or `adopt`"));
        let relaunched = launched.filter(|_| exists).map(|_| format!("`{id}` names a server that exists. Drop its `launch` or `order`, or its native ID"));
        let lacking = created.and_then(|offering| offering.lacks).map(|lacks| format!("`{id}` needs {lacks} to launch in"));
        let loose = created.filter(|offering| offering.unattached && !is_attached());
        let loose = loose.map(|_| format!("`{id}` has no network to launch in. State one in `launch`, or list `{id}` in a subnet of a network at its provider"));
        let unpaired = created.is_some() && matches!(capacity, Capacity::Digitalocean(digitalocean::Droplet { launch: Some(digitalocean::Launch { subnet: Some(_), vpc: None, .. }), .. }));
        let unpaired = (unpaired && !is_attached()).then(|| format!("`{id}` states a subnet without the VPC that holds it. State `vpc` beside it"));
        let doubled = (is_direct && (user.is_some() || port.is_some() || private.is_some()))
            .then(|| format!("`{id}` is reached over SSH. State its `user` and `port` in `ssh`, and drop `private`, which is for a provider's server"));
        let unnamed = created.and_then(|offering| offering.login.refused(user.as_ref())).map(|reason| format!("`{id}` {reason}"));
        let is_closed = created.is_some_and(|offering| offering.login == Login::Root) && port.is_some_and(|port| port != Ssh::default_port());
        let closed = is_closed.then(|| format!("`{id}` launches with SSH on port {} alone. Another port needs a post-install script in the order that sets it", Ssh::default_port()));
        let boot = self.boot.as_ref().and_then(|boot| match capacity {
            Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Google(_) | Capacity::Incus(_) if created.is_none() => Some("state a launch image to size a new boot disk"),
            Capacity::Incus(_) if boot.kind.is_some() => Some("the Incus storage pool fixes the boot disk type"),
            Capacity::Azure(_) if boot.kind.as_ref().is_some_and(|kind| kind.iops.is_some() || kind.throughput.is_some()) => Some("Azure fixes the IOPS and throughput of a boot disk from its type"),
            Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Google(_) | Capacity::Incus(_) => None,
            Capacity::Digitalocean(_) | Capacity::Hostinger(_) => Some("the provider fixes the boot disk from the machine size"),
            Capacity::Ssh(_) => Some("an SSH machine already has a boot disk"),
        });

        let ssh = match self.reach() {
            Reach::Direct(_, login) | Reach::Created(login) | Reach::Found(login) => Some(login),
            Reach::Priced => None,
        };
        let networks = scope.environment.subnets_for(id).map(|(network, _)| network).collect::<Vec<_>>();
        let sources = networks.iter().copied().map(Some).chain(networks.is_empty().then_some(None)).any(|network| !scope.environment.operator_ranges(network).is_empty());
        let missing = (self.upkeep.firewall && ssh.as_ref().is_some_and(|login| login.private != Some(true) || networks.is_empty()) && !sources)
            .then(|| format!("`{id}` needs SSH source ranges in `operators` of its network or environment"));
        let files = at.keys(&["upkeep", "files"]);
        let modes = self.upkeep.files.iter().filter(|(_, file)| file.mode > 0o777).map(move |(path, _)| files.keys(&[path.as_ref(), "mode"]).refuse("state the file mode from 0 to 511"));
        at.faults([
            (&["capacity"], issued),
            (&["capacity"], relaunched),
            (&["capacity"], lacking),
            (&["capacity"], loose),
            (&["capacity", "digitalocean.droplet", "launch", "subnet"], unpaired),
            (&["connection"], doubled),
            (&["connection", "user"], unnamed),
            (&["connection", "port"], closed),
            (&["boot"], boot.map(|reason| format!("`{id}`: {reason}"))),
            (&["upkeep", "firewall"], missing),
        ])
        .chain(modes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach<'machine> {
    Direct(&'machine Host, ServerConnection),
    Created(ServerConnection),
    Found(ServerConnection),
    Priced,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConnection {
    pub user: UserName,
    pub port: NonZero<u16>,
    pub private: Option<bool>,
}

#[record(PartialOrd, Ord)]
#[schemars(description = "Existing machine reached over SSH. The login user must have passwordless sudo. By default, use the private key stored under the machine name.")]
pub struct Ssh {
    #[schemars(description = "Hostname or IP address of the SSH server.")]
    pub host: Host,
    #[schemars(description = "SSH username. Defaults to `root`.")]
    pub user: Option<UserName> = None,
    #[schemars(description = "SSH port. Defaults to 22.")]
    pub port: Option<NonZero<u16>> = None,
}

impl Ssh {
    #[must_use]
    pub const fn default_port() -> NonZero<u16> { const { NonZero::new(22).unwrap() } }
}

// --- [CONNECTION]

#[record(Default)]
#[schemars(rename = "MachineConnection", description = "SSH authentication, host verification, and connection settings.")]
pub struct Connection {
    #[schemars(description = "Login on a provider's server. Defaults to `root`. AWS needs it stated. Azure, DigitalOcean and Google need one other than `root`, \
                              which Hostinger creates only by a post-install script.")]
    pub user: Option<UserName> = None,
    #[schemars(description = "SSH port on a provider's server. Defaults to 22. New servers listen on it from their first boot, on Hostinger only by a post-install script.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Use a private address reachable from the engine. Defaults to the kind a new server launches with. On a server that exists, a public address comes before a private one.")]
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
        key: Option<PublicKey>,
        #[schemars(description = "SSH agent socket path. Defaults to `SSH_AUTH_SOCK`.")]
        socket: Option<String>,
    },
    #[serde(rename = "sshCertificate")]
    #[schemars(description = "OpenSSH user certificate for the private key stored under the machine name.", transform = builder(&["certificate"]))]
    Certificate {
        #[schemars(description = "Contents of the OpenSSH user certificate file, usually named `-cert.pub`.")]
        certificate: Certificate,
    },
}

#[record]
#[schemars(description = "OpenSSH host verification by pinned key or certificate authority.")]
pub enum HostIdentity {
    #[schemars(description = "Expected OpenSSH host public key.")]
    #[serde(rename = "hostKey")]
    Key(PublicKey),
    #[schemars(description = "OpenSSH public key of the authority trusted to sign host certificates.")]
    #[serde(rename = "hostAuthority")]
    Authority(PublicKey),
}

#[record(Default)]
#[schemars(rename = "SshAlgorithms", description = "SSH algorithm preferences by category. Empty lists use the engine defaults.")]
pub struct Algorithms {
    pub key_exchange: Vec<KeyExchange> = Vec::new(),
    pub host_key: Vec<HostKeyAlgorithm> = Vec::new(),
    pub cipher: Vec<Cipher> = Vec::new(),
    pub mac: Vec<Mac> = Vec::new(),
    pub compression: Vec<Compression> = Vec::new(),
}

text! {
    PublicKey(withheld "the content of an OpenSSH public key file, such as `ssh-ed25519 AAAAC3Nza… ops@example.com`", r"[a-z0-9@.-]+ AAAA[A-Za-z0-9+/]+={0,2}(?: [^\n]*)?\s*")
        where |key: &str| !key.split_once(' ').is_some_and(|(algorithm, _)| algorithm.contains("-cert"));
    Certificate(
        withheld "the content of an OpenSSH certificate file, such as `ssh-ed25519-cert-v01@openssh.com AAAAIHNza… ops`",
        r"[a-z0-9-]+-cert(?:-v01@openssh\.com)? AAAA[A-Za-z0-9+/]+={0,2}(?: [^\n]*)?\s*"
    );
    KeyExchange(
        verbatim "an SSH key exchange such as `mlkem768x25519-sha256`, `curve25519-sha256`, `ecdh-sha2-nistp256` or `diffie-hellman-group16-sha512`",
        concat!(
            r"mlkem768(?:x25519|nistp256)-sha256|mlkem1024nistp384-sha384|curve25519-sha256(?:@libssh\.org)?|ecdh-sha2-nistp(?:256|384|521)",
            "|diffie-hellman-group(?:-exchange-sha(?:1|256)|1-sha1|14-sha(?:1|256)|1[5-8]-sha512)"
        )
    );
    HostKeyAlgorithm(
        verbatim "an SSH host key algorithm such as `ssh-ed25519`, `ecdsa-sha2-nistp256` or `rsa-sha2-512`",
        "ssh-ed25519|ecdsa-sha2-nistp(?:256|384|521)|rsa-sha2-(?:256|512)|ssh-rsa|ssh-mldsa(?:44-ed25519|87-p384)"
    );
    Cipher(
        verbatim "an SSH cipher such as `chacha20-poly1305@openssh.com`, `aes256-gcm@openssh.com` or `aes256-ctr`",
        r"chacha20-poly1305@openssh\.com|aes(?:128|256)-gcm@openssh\.com|aes(?:128|192|256)-(?:ctr|cbc)"
    );
    Mac(verbatim "an SSH message authentication code such as `hmac-sha2-256-etm@openssh.com` or `hmac-sha2-512`", r"hmac-sha(?:1|2-256|2-512)(?:-etm@openssh\.com)?");
    Compression(verbatim "an SSH compression: `none`, `zlib` or `zlib@openssh.com`", r"none|zlib(?:@openssh\.com)?");
}

// --- [CAPACITY]

#[record(PartialOrd, Ord, derive_more::Display, derive_more::From)]
#[schemars(description = "Server at a provider, or an existing machine reached over SSH.")]
pub enum Capacity {
    #[schemars(description = "Existing machine reached over SSH.", transform = builder(&[]))]
    #[display("SSH {}{}", _0.host, prefixed(" as ", _0.user.as_ref()))]
    Ssh(Ssh),
    #[serde(rename = "digitalocean.droplet")]
    #[schemars(transform = builder(&[]))]
    #[display("DigitalOcean {}{}", _0.size, prefixed(" in ", _0.region.as_ref()))]
    Digitalocean(digitalocean::Droplet),
    #[serde(rename = "aws.ec2")]
    #[schemars(transform = builder(&[]))]
    #[display("AWS EC2 {} in {}", _0.instance_type, _0.zone.as_deref().unwrap_or(&_0.region))]
    Aws(aws::Ec2),
    #[serde(rename = "azure.virtualMachine")]
    #[schemars(transform = builder(&[]))]
    #[display("Azure VM {} in {}{}", _0.size, _0.region, prefixed(" zone ", _0.zone.as_ref()))]
    Azure(azure::VirtualMachine),
    #[serde(rename = "google.compute")]
    #[schemars(transform = builder(&[]))]
    #[display("Google Cloud Compute Engine {} in {}/{}", _0.machine_type, _0.project, _0.zone)]
    Google(google::Compute),
    #[serde(rename = "hostinger.vps")]
    #[schemars(transform = builder(&[]))]
    #[display("Hostinger VPS {}{}", _0.plan, prefixed(" in data center ", _0.data_center))]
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
    pub fn credential_scope(&self) -> Option<&VariableName> { self.provider_scope()?.credential }

    #[must_use]
    pub fn security_groups(&self) -> &[ProviderName] { if let Self::Aws(aws::Ec2 { launch: Some(launch), .. }) = self { &launch.security_groups } else { &[] } }

    pub(crate) fn launch_subnet(&self) -> Option<&str> { self.offering()?.subnet }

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
    pub(crate) subnet: Option<&'machine str> = None,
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
    fn refused(self, user: Option<&UserName>) -> Option<&'static str> {
        let is_root = user.is_none_or(|user| *user == UserName::default());
        match self {
            Self::Any => None,
            Self::Root => (!is_root).then_some("launches with `root` alone. Another login needs a post-install script in the order that creates it"),
            Self::Stated => user.is_none().then_some("needs the login its image or launch supplies, such as `ubuntu`"),
            Self::Unprivileged => is_root.then_some("needs a login other than `root`, such as `deploy`, as a new server of this provider accepts no `root`"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub(crate) enum AssetOption {
    #[display("a resource group")]
    ResourceGroup,
    #[display("a disk kind")]
    DiskKind,
    #[display("a storage pool")]
    StoragePool,
    #[display("a device name")]
    Device,
    #[display("a LUN")]
    Lun,
    #[display("a network interface")]
    Interface,
    #[display("the IPv6 family")]
    Ipv6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ProviderScope<'machine> {
    pub credential: Option<&'machine VariableName>,
    pub location: ProviderLocation<'machine>,
}

impl ProviderScope<'_> {
    #[must_use]
    pub fn shares_region(self, other: Self) -> bool {
        self.credential == other.credential
            && match (self.location, other.location) {
                (ProviderLocation::Aws { region, .. }, ProviderLocation::Aws { region: other, .. }) => region == other,
                (ProviderLocation::Azure { subscription, region, .. }, ProviderLocation::Azure { subscription: account, region: other, .. }) =>
                    subscription.eq_ignore_ascii_case(account) && region.eq_ignore_ascii_case(other),
                (ProviderLocation::Digitalocean { region }, ProviderLocation::Digitalocean { region: other }) => region.zip(other).is_none_or(|(region, other)| region == other),
                (ProviderLocation::Google { project, .. }, ProviderLocation::Google { project: other, .. }) => project == other,
                (ProviderLocation::Hostinger { data_center }, ProviderLocation::Hostinger { data_center: other }) => data_center.zip(other).is_none_or(|(center, other)| center == other),
                (ProviderLocation::Incus { .. }, ProviderLocation::Incus { .. }) => self.location == other.location,
                _ => false,
            }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ProviderLocation<'machine> {
    Aws { region: &'machine str, zone: Option<&'machine str> },
    Azure { subscription: &'machine str, region: &'machine str, zone: Option<&'machine str> },
    Digitalocean { region: Option<&'machine str> },
    Google { project: &'machine str, zone: Option<&'machine str> },
    Hostinger { data_center: Option<NonZero<u64>> },
    Incus { endpoint: &'machine incus::Endpoint, project: &'machine str },
}

impl<'machine> ProviderLocation<'machine> {
    #[must_use]
    pub const fn zone(self) -> Option<&'machine str> {
        match self {
            Self::Aws { zone, .. } | Self::Azure { zone, .. } | Self::Google { zone, .. } => zone,
            Self::Digitalocean { .. } | Self::Hostinger { .. } | Self::Incus { .. } => None,
        }
    }
}

// --- [RETIREMENT]

#[record]
#[schemars(rename = "RetireMachine", description = "Server to remove from its provider account, declared where its machine was.", transform = builder(&["machine", "capacity", "providerId"]))]
pub struct Retirement {
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Account and location of the server to retire. At Hostinger, its renewal ends and it runs until its paid term is over.")]
    pub capacity: Capacity,
    #[schemars(description = "Provider-assigned ID of the server to retire. The environment must already manage it.")]
    pub provider_id: ProviderName,
    #[schemars(description = "What becomes of its disks. DigitalOcean, Hostinger and Incus delete the root disk with the server, so state `delete` there.")]
    pub storage: StorageDisposition = StorageDisposition::Retain,
}

impl Retirement {
    pub(crate) fn check(&self, at: &Site) -> Option<Refusal> {
        let (field, reason) = match (&self.capacity, self.storage) {
            (Capacity::Ssh(_), _) => ("capacity", "is reached over SSH, so no provider can retire it"),
            (Capacity::Digitalocean(_) | Capacity::Hostinger(_) | Capacity::Incus(_), StorageDisposition::Retain) => ("storage", "loses its root disk with the server. State `delete` to accept that"),
            (Capacity::Digitalocean(_) | Capacity::Hostinger(_) | Capacity::Incus(_), StorageDisposition::Delete) | (Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Google(_), _) => return None,
        };
        Some(at.key(field).refuse(format!("`{}` {reason}", self.machine)))
    }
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
        let circular = || looped.contains_key(id).then(|| format!("`{id}` is reached through itself, over the machines its `jump` leads to"));
        Some(Site::from(id).keys(&["connection", "jump"]).refuse(scope.absent(jump).or_else(circular)?))
    })
}
