use core::{num::NonZero, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use zirbana_costs::rates::Rate;

use self::upkeep::Upkeep;
use crate::errors::{InvalidValue, Refusal, Site, prefixed};
use crate::names::{Host, Name, UserName, VariableName, text};
use crate::provider::{Login, Offering, ProviderName, ProviderScope, aws, azure, digitalocean, google, hostinger, incus};
use crate::quantities::{Duration, Size};
use crate::reference::{Address, Id, Kind, Origin, ResourceOptions, Segment};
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
    #[schemars(description = "Place that fails as a whole, such as a building or a rack. Copies and standbys are spread over machines whose sites differ. Defaults to the zone or region \
        that the supplier names. Over SSH it is unknown until you state it.")]
    pub site: Option<Name> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
    #[schemars(skip)]
    pub pool: Option<Id<{ Kind::MachinePool }>> = None,
}

#[record(PartialOrd, Ord)]
#[schemars(description = "Capacity and optional provider disk type for the boot disk of a new machine.")]
pub struct BootDisk {
    pub size: Size,
    #[schemars(description = "Provider disk type. Incus uses the type of its storage pool. Azure boot disks take no provisioned IOPS or throughput.")]
    pub kind: Option<assets::DiskKind> = None,
}

impl Machine {
    #[must_use]
    pub fn declaration(&self) -> Address { self.pool.as_ref().map_or_else(|| Address::from(&self.id), Address::from) }

    #[must_use]
    pub const fn is_permanent(&self) -> bool { self.pool.is_none() }

    #[must_use]
    pub fn reach(&self) -> Reach<'_> {
        let login = |user: &Option<UserName>, port: Option<NonZero<u16>>| ServerConnection { user: user.clone().unwrap_or_default(), port: port.unwrap_or(Ssh::default_port()), private: None };
        let server = |private| ServerConnection { private, ..login(&self.connection.user, self.connection.port) };
        match (&self.capacity, &self.origin) {
            (Capacity::Ssh(Ssh { host, user, port }), _) => Reach::Direct(host, login(user, *port)),
            (_, Origin::Existing(_) | Origin::Adopt(_)) => Reach::Found(server(self.connection.private)),
            (_, Origin::Create) => match self.launch() {
                Some(offering) => Reach::Created(server(self.connection.private.or(Some(offering.private)))),
                None => Reach::Priced,
            },
        }
    }

    #[must_use]
    pub fn server(&self) -> Option<ServerConnection> { if let Reach::Created(login) | Reach::Found(login) = self.reach() { Some(login) } else { None } }

    pub(crate) fn unserved(&self) -> Option<String> { (self.reach() == Reach::Priced).then(|| format!("`{}` has a price but no server to deploy to", self.id)) }

    pub(crate) fn launch(&self) -> Option<Offering<'_>> { self.capacity.offering().filter(|offering| offering.launches && self.origin == Origin::Create) }

    pub(crate) fn check(&self, at: &Site) -> impl Iterator<Item = Refusal> + use<> {
        let Self { capacity, connection: Connection { user, port, private, .. }, boot, origin, .. } = self;
        let (id, launch) = (self.declaration(), self.launch());
        let (is_direct, exists) = (matches!(capacity, Capacity::Ssh(_)), origin.id().is_some());
        let issued = (is_direct && exists).then(|| format!("`{id}` is reached over SSH, where no provider issues a native ID. Drop `existing` or `adopt`"));
        let relaunched = capacity.offering().filter(|offering| offering.launches && exists);
        let relaunched = relaunched.map(|_| format!("`{id}` names a server that exists. Drop its `launch` or `order`, or its native ID"));
        let lacking = launch.and_then(|offering| offering.lacks).map(|lacks| format!("`{id}` needs {lacks} to launch in"));
        let doubled = (is_direct && (user.is_some() || port.is_some() || private.is_some()))
            .then(|| format!("`{id}` is reached over SSH. State its `user` and `port` in `ssh`, and drop `private`, which is for a provider's server"));
        let unnamed = launch.and_then(|offering| offering.login.refused(user.as_ref())).map(|reason| format!("`{id}` {reason}"));
        let is_closed = launch.is_some_and(|offering| offering.login == Login::Root) && port.is_some_and(|port| port != Ssh::default_port());
        let closed = is_closed.then(|| format!("`{id}` launches with SSH on port {} alone. Another port needs a post-install script in the order that sets it", Ssh::default_port()));
        let boot = boot.as_ref().and_then(|boot| match capacity {
            Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Google(_) | Capacity::Incus(_) if launch.is_none() => Some("state a launch image to size a new boot disk"),
            Capacity::Incus(_) if boot.kind.is_some() => Some("the Incus storage pool fixes the boot disk type"),
            Capacity::Azure(_) if boot.kind.as_ref().is_some_and(|kind| kind.iops.is_some() || kind.throughput.is_some()) => Some("Azure fixes the IOPS and throughput of a boot disk from its type"),
            Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Google(_) | Capacity::Incus(_) => None,
            Capacity::Digitalocean(_) | Capacity::Hostinger(_) => Some("the provider fixes the boot disk from the machine size"),
            Capacity::Ssh(_) => Some("an SSH machine already has a boot disk"),
        });
        at.faults([
            (&["capacity"], issued),
            (&["capacity"], relaunched),
            (&["capacity"], lacking),
            (&["connection"], doubled),
            (&["connection", "user"], unnamed),
            (&["connection", "port"], closed),
            (&["boot"], boot.map(|reason| format!("`{id}`: {reason}"))),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach<'machine> {
    Direct(&'machine Host, ServerConnection),
    Created(ServerConnection),
    Found(ServerConnection),
    Priced,
}

impl Reach<'_> {
    #[must_use]
    pub fn login(self) -> Option<ServerConnection> {
        match self {
            Self::Direct(_, login) | Self::Created(login) | Self::Found(login) => Some(login),
            Self::Priced => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, crate::Rewrite)]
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

crate::Rewrite! { PublicKey, Certificate, KeyExchange, HostKeyAlgorithm, Cipher, Mac, Compression }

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
    pub(crate) fn offering(&self) -> Option<Offering<'_>> {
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

// --- [POOLS]

#[record]
#[schemars(
    description = "Machines that the engine orders while the others lack room, and retires once the work fits without them. Members are named after the pool, such as `machine:burst-1`.",
    transform = builder(&["id", "capacity", "max"])
)]
pub struct MachinePool {
    pub id: Id<{ Kind::MachinePool }>,
    #[schemars(description = "Server that each member is, with its `launch` or `order`.")]
    pub capacity: Capacity,
    #[schemars(description = "Most members at one time.")]
    pub max: NonZero<u16>,
    #[schemars(description = "Members to keep while the work fits without them. Defaults to none.")]
    pub min: u16 = 0,
    #[schemars(description = "Most that all members may cost together. The engine then orders no member without a known price in this currency. Omit to limit their number alone.")]
    pub spend: Option<Rate> = None,
    #[schemars(description = "Time for which the work has to fit without a member before it leaves. Defaults to 10 minutes.")]
    pub stabilization: Duration = Duration::from_secs(const { NonZero::new(600).unwrap() }),
    #[schemars(description = "SSH login, authentication, host verification, routing, and connection settings of each member.")]
    pub connection: Connection = Connection { .. },
    #[serde(skip_serializing_if = "Upkeep::is_empty")]
    pub upkeep: Upkeep = Upkeep { .. },
    #[schemars(description = "Boot disk of each member at AWS, Azure, Google Cloud or Incus.")]
    pub boot: Option<BootDisk> = None,
    #[schemars(description = "Place that fails as a whole and holds every member, such as a building. Defaults to the zone or region that the supplier names for each.")]
    pub site: Option<Name> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl MachinePool {
    fn member(pool: &Name, number: u16) -> Result<Id<{ Kind::Machine }>, InvalidValue> { Id::parse_name(&format!("{pool}-{number}")) }

    pub(crate) fn members(&self) -> impl Iterator<Item = Machine> {
        let Self { id, capacity, max, connection, upkeep, boot, site, options, .. } = self;
        (1..=max.get()).filter_map(move |number| {
            let former = options.aliases.iter().filter_map(|former| Id::<{ Kind::MachinePool }>::try_from(&former.0).ok());
            let aliases = former.filter_map(|pool| Some(Address::from(&Self::member(pool.name(), number).ok()?).into())).collect();
            Some(Machine {
                id: Self::member(id.name(), number).ok()?,
                capacity: capacity.clone(),
                connection: connection.clone(),
                upkeep: upkeep.clone(),
                boot: boot.clone(),
                site: site.clone(),
                options: ResourceOptions { aliases, ..*options },
                pool: Some(id.clone()),
                ..
            })
        })
    }

    pub(crate) fn check(&self, at: &Site) -> impl Iterator<Item = Refusal> + use<> {
        let Self { id, capacity, max, min, spend, boot, connection, .. } = self;
        let unnamed = Self::member(id.name(), max.get()).err().map(|_| format!("`{id}` is too long a name to give its member {max} one of its own"));
        let is_ordered = capacity.offering().is_some_and(|offering| offering.launches);
        let unordered = (!is_ordered).then(|| format!("`{id}` orders its members. State the `launch` or `order` of its capacity"));
        let inverted = (*min > max.get()).then(|| format!("{min} members are more than the {max} of `max`"));
        let is_single = matches!(capacity, Capacity::Azure(azure::VirtualMachine { launch: Some(azure::Launch { network_interface: Some(_), .. }), .. }));
        let joined = (is_single && max.get() > 1).then(|| format!("one network interface serves one member. Let a subnet list `{id}` in its place"));
        let is_unsized = spend.is_some() && boot.is_none() && matches!(capacity, Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Google(_));
        let unpriced = is_unsized.then(|| "this supplier charges for the boot disk apart, so a member without a stated size has no known price. State `boot`".to_owned());
        let is_pinned = matches!(connection.host, Some(HostIdentity::Key(_)));
        let pinned = is_pinned.then(|| "each member has a host key of its own. Leave this one out, or state the `hostAuthority` that signs them".to_owned());
        let launch = &["capacity", "azure.virtualMachine", "launch", "networkInterface"];
        at.faults([(&["id"], unnamed), (&["capacity"], unordered), (launch, joined), (&["min"], inverted), (&["spend"], unpriced), (&["connection", "host"], pinned)])
    }
}

#[expect(clippy::module_name_repetitions, reason = "`Machine` is the machine itself")]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, derive_more::From, crate::Rewrite)]
#[schemars(untagged, inline)]
pub enum MachineReference {
    Machine(Id<{ Kind::Machine }>),
    Pool(Id<{ Kind::MachinePool }>),
}

impl MachineReference {
    #[must_use]
    pub fn includes(&self, machine: &Machine) -> bool {
        match self {
            Self::Machine(id) => *id == machine.id,
            Self::Pool(pool) => machine.pool.as_ref() == Some(pool),
        }
    }
}

impl FromStr for MachineReference {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> { Self::try_from(&text.parse::<Address>()?) }
}

impl TryFrom<&Address> for MachineReference {
    type Error = InvalidValue;

    fn try_from(value: &Address) -> Result<Self, Self::Error> {
        match value.segments() {
            [Segment::Machine(_)] => Id::try_from(value).map(Self::Machine),
            [Segment::MachinePool(_)] => Id::try_from(value).map(Self::Pool),
            _ => Err(InvalidValue::new("a machine or a machine pool, such as `machine:web` or `machine-pool:burst`", value.to_string())),
        }
    }
}

impl From<&MachineReference> for Address {
    fn from(value: &MachineReference) -> Self {
        match value {
            MachineReference::Machine(machine) => machine.into(),
            MachineReference::Pool(pool) => pool.into(),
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

#[words]
pub enum StorageDisposition {
    Retain,
    Delete,
}
